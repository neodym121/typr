//! Incremental live typing into the focused system field for TinyASR Realtime
//! mode, and in-place replacement when recognition or post-processing finishes.
//!
//! Uses a character-level common-prefix diff so appends send zero backspaces
//! and small revisions only replace the changed tail. Short single-line edits
//! go straight through Win32 `SendInput` (`VK_BACK` + `KEYEVENTF_UNICODE`)
//! without touching the clipboard; long or multi-line final replacements use
//! `paste::paste_text` so newlines never press Enter in chat inputs.

use std::sync::atomic::AtomicBool;
#[cfg(target_os = "windows")]
use std::sync::atomic::Ordering;
#[cfg(target_os = "windows")]
use std::time::Duration;

/// Minimal edit transforming `current` into `target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    /// Number of trailing Unicode scalar values to delete with Backspace.
    pub backspaces: usize,
    /// Text to insert after deleting `backspaces` characters.
    pub insert: String,
}

/// Computes the shortest suffix replacement from `current` to `target`.
pub fn compute_edit(current: &str, target: &str) -> TextEdit {
    let mut prefix_bytes = 0usize;
    let mut prefix_chars = 0usize;
    for (a, b) in current.chars().zip(target.chars()) {
        if a != b {
            break;
        }
        prefix_bytes += a.len_utf8();
        prefix_chars += 1;
    }
    let total_current_chars = current.chars().count();
    TextEdit {
        backspaces: total_current_chars - prefix_chars,
        insert: target[prefix_bytes..].to_string(),
    }
}

/// Tracks what has been typed into `target_hwnd` during one dictation so
/// partial updates and final post-processing edits stay aligned.
pub struct LiveTyper {
    target_hwnd: isize,
    typed: String,
    focus_lost: bool,
}

impl LiveTyper {
    pub fn new(target_hwnd: isize) -> Self {
        Self {
            target_hwnd,
            typed: String::new(),
            focus_lost: false,
        }
    }

    pub fn typed(&self) -> &str {
        &self.typed
    }

    pub fn focus_lost(&self) -> bool {
        self.focus_lost
    }

    fn has_focus(&mut self) -> bool {
        if self.focus_lost {
            return false;
        }
        if self.target_hwnd != 0 && crate::paste::foreground_window() != self.target_hwnd {
            self.focus_lost = true;
            log::warn!("Live typing stopped: active window changed");
            return false;
        }
        true
    }

    /// Updates the focused field from `self.typed` to `target`.
    /// Returns `Ok(true)` if applied (or already equal), `Ok(false)` if focus
    /// moved away from the original window.
    pub fn apply(
        &mut self,
        target: &str,
        is_final: bool,
        stop_flag: &AtomicBool,
    ) -> Result<bool, String> {
        let edit = compute_edit(&self.typed, target);
        if edit.backspaces == 0 && edit.insert.is_empty() {
            return Ok(true);
        }
        if !self.has_focus() {
            return Ok(false);
        }

        let use_paste = is_final
            && (edit.insert.contains(['\r', '\n']) || edit.insert.chars().count() > 30);

        if use_paste {
            if edit.backspaces > 0 {
                send_edit(edit.backspaces, "", false, stop_flag)?;
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            if !self.has_focus() {
                return Ok(false);
            }
            crate::paste::paste_text(&edit.insert)?;
        } else {
            let restore_mods = !is_final;
            send_edit(edit.backspaces, &edit.insert, restore_mods, stop_flag)?;
        }

        self.typed.clear();
        self.typed.push_str(target);
        Ok(true)
    }

    /// Erases any text typed live into the focused window (used on Cancel).
    pub fn rollback(&mut self, stop_flag: &AtomicBool) {
        if self.typed.is_empty() {
            return;
        }
        if let Err(e) = self.apply("", true, stop_flag) {
            log::warn!("Could not erase live-typed text on cancel: {}", e);
        }
    }
}

#[cfg(target_os = "windows")]
fn send_edit(
    backspaces: usize,
    insert: &str,
    restore_mods: bool,
    stop_flag: &AtomicBool,
) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, VK_BACK, VK_LCONTROL, VK_LMENU,
        VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
    };

    const FAST_BACK_LIMIT: usize = 4;
    const BACK_CHUNK: usize = 10;
    const MAX_INPUT_BATCH: usize = 128;
    // Unassigned VK used to suppress menu bar / Start Menu activation when
    // lifting Alt or Win without triggering a command.
    const VK_MENU_MASK: u16 = 0xE8;

    fn key_event(vk: u16, flags: u32) -> INPUT {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn unicode_event(unit: u16, key_up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: if key_up {
                        KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                    } else {
                        KEYEVENTF_UNICODE
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send_batch(inputs: &[INPUT]) -> Result<(), String> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent as usize != inputs.len() {
            return Err(format!(
                "SendInput delivered {} of {} events",
                sent,
                inputs.len()
            ));
        }
        Ok(())
    }

    fn is_down(vk: u16) -> bool {
        (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
    }

    let left_alt_hidden = crate::modifier_hotkey::is_left_alt_hidden();
    let mod_vks = [
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ];
    let lifted: Vec<u16> = mod_vks
        .into_iter()
        .filter(|&vk| !(vk == VK_LMENU && left_alt_hidden) && is_down(vk))
        .collect();
    let needs_mask = lifted
        .iter()
        .any(|&vk| matches!(vk, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN));

    let mut lifted_sent = false;
    let push_lift = |buf: &mut Vec<INPUT>, lifted_sent: &mut bool| {
        if *lifted_sent || lifted.is_empty() {
            return;
        }
        if needs_mask {
            buf.push(key_event(VK_MENU_MASK, 0));
            buf.push(key_event(VK_MENU_MASK, KEYEVENTF_KEYUP));
        }
        for &vk in &lifted {
            buf.push(key_event(vk, KEYEVENTF_KEYUP));
        }
        *lifted_sent = true;
    };

    let utf16_units: Vec<u16> = insert.encode_utf16().collect();

    // Fast path: single atomic SendInput call for appends and tiny revisions.
    let single_size = (if needs_mask { 2 } else { 0 })
        + lifted.len() * if restore_mods { 2 } else { 1 }
        + backspaces * 2
        + utf16_units.len() * 2;
    if backspaces <= FAST_BACK_LIMIT && single_size <= MAX_INPUT_BATCH {
        let mut buf = Vec::with_capacity(single_size);
        push_lift(&mut buf, &mut lifted_sent);
        for _ in 0..backspaces {
            buf.push(key_event(VK_BACK, 0));
            buf.push(key_event(VK_BACK, KEYEVENTF_KEYUP));
        }
        for unit in &utf16_units {
            buf.push(unicode_event(*unit, false));
            buf.push(unicode_event(*unit, true));
        }
        if restore_mods && lifted_sent && !stop_flag.load(Ordering::Acquire) {
            for &vk in lifted.iter().rev() {
                buf.push(key_event(vk, 0));
            }
        }
        return send_batch(&buf);
    }

    // Chunked path: paces backspaces so Electron/Chromium rich-text editors
    // (Discord, Slack, etc.) process every deletion without dropping chars.
    let mut remaining_backs = backspaces;
    while remaining_backs > 0 {
        let count = remaining_backs.min(BACK_CHUNK);
        let mut buf = Vec::with_capacity(lifted.len() + 2 + count * 2);
        push_lift(&mut buf, &mut lifted_sent);
        for _ in 0..count {
            buf.push(key_event(VK_BACK, 0));
            buf.push(key_event(VK_BACK, KEYEVENTF_KEYUP));
        }
        send_batch(&buf)?;
        remaining_backs -= count;
        if remaining_backs > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    if backspaces > 8 && !insert.is_empty() {
        std::thread::sleep(Duration::from_millis(15));
    }

    let units_per_batch = (MAX_INPUT_BATCH / 2).max(2);
    let mut idx = 0;
    while idx < utf16_units.len() {
        let mut end = (idx + units_per_batch).min(utf16_units.len());
        // Keep UTF-16 surrogate pairs together in the same SendInput call.
        if end < utf16_units.len() && end > idx && (0xD800..=0xDBFF).contains(&utf16_units[end - 1]) {
            end -= 1;
        }
        let chunk = &utf16_units[idx..end];
        let mut buf = Vec::with_capacity(lifted.len() + 2 + chunk.len() * 2);
        push_lift(&mut buf, &mut lifted_sent);
        for unit in chunk {
            buf.push(unicode_event(*unit, false));
            buf.push(unicode_event(*unit, true));
        }
        send_batch(&buf)?;
        idx = end;
    }

    if restore_mods && lifted_sent && !stop_flag.load(Ordering::Acquire) {
        let mut buf = Vec::with_capacity(lifted.len());
        for &vk in lifted.iter().rev() {
            buf.push(key_event(vk, 0));
        }
        send_batch(&buf)?;
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn send_edit(
    _backspaces: usize,
    _insert: &str,
    _restore_mods: bool,
    _stop_flag: &AtomicBool,
) -> Result<(), String> {
    Err("Live typing is supported on Windows only".to_string())
}

#[cfg(test)]
mod tests {
    use super::{compute_edit, TextEdit};

    #[test]
    fn test_compute_edit_append_revise_and_delete() {
        assert_eq!(
            compute_edit("", "Привет"),
            TextEdit {
                backspaces: 0,
                insert: "Привет".to_string(),
            }
        );
        assert_eq!(
            compute_edit("Привет", "Привет мир"),
            TextEdit {
                backspaces: 0,
                insert: " мир".to_string(),
            }
        );
        assert_eq!(
            compute_edit("Привет мир как", "Привет, мир. Как дела"),
            TextEdit {
                backspaces: 8,
                insert: ", мир. Как дела".to_string(),
            }
        );
        assert_eq!(
            compute_edit("Привет мир", ""),
            TextEdit {
                backspaces: 10,
                insert: String::new(),
            }
        );
        assert_eq!(
            compute_edit("same", "same"),
            TextEdit {
                backspaces: 0,
                insert: String::new(),
            }
        );
    }

    #[test]
    fn test_compute_edit_handles_multibyte_and_emoji() {
        assert_eq!(
            compute_edit("hello 🙂!", "hello 😎?"),
            TextEdit {
                backspaces: 2,
                insert: "😎?".to_string(),
            }
        );
    }
}
