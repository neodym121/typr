//! A hotkey of modifier keys alone, such as Ctrl+Alt (quick ask) or Ctrl
//! (dictation). The global shortcut plugin needs a key besides the
//! modifiers, so a low-level keyboard hook watches them on a thread of its
//! own. A hotkey of several modifiers fires when they are held together,
//! with nothing else, and let go: a key or another modifier pressed
//! meanwhile cancels it, so Ctrl+Alt+Delete, Ctrl+Alt+T or typing with AltGr
//! never trigger it. A dictation hotkey may also report the press itself
//! (push to talk), and a single modifier works too, though tapping it then
//! only counts when nothing else is pressed meanwhile. Nothing is swallowed,
//! the keys still reach the app in front, except a lone Alt: its events are
//! hidden from the app (left Alt only), because Windows opens the window's
//! menu on a lone Alt and the focus would leave the field being dictated
//! into. The hook exists only while a hotkey of modifiers alone is set, and
//! serves one hotkey per slot.

const CTRL: u8 = 1;
const SHIFT: u8 = 2;
const ALT: u8 = 4;
const WIN: u8 = 8;

/// A hotkey made of them alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Modifiers(u8);

impl Modifiers {
    /// A hotkey of two or more modifiers and nothing else, e.g. "Ctrl+Alt".
    pub fn parse(hotkey: &str) -> Option<Modifiers> {
        Self::parse_least(hotkey, 2)
    }

    /// A hotkey of one or more modifiers and nothing else, e.g. "Alt".
    pub fn parse_alone(hotkey: &str) -> Option<Modifiers> {
        Self::parse_least(hotkey, 1)
    }

    fn parse_least(hotkey: &str, least: u32) -> Option<Modifiers> {
        let mut bits = 0;
        let mut count = 0;
        for part in hotkey.split('+').map(str::trim).filter(|part| !part.is_empty()) {
            let bit = match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => CTRL,
                "shift" => SHIFT,
                "alt" => ALT,
                "super" | "meta" | "win" => WIN,
                _ => return None,
            };
            bits |= bit;
            count += 1;
        }
        // A repeated modifier ("Ctrl+Ctrl") is not a hotkey, and neither is
        // the Windows key alone: it belongs to the Start menu
        if count < least || bits.count_ones() != count || (bits == WIN && count == 1) {
            return None;
        }
        Some(Modifiers(bits))
    }
}

/// What a bound hotkey is for; each can have its own chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Dictation,
    Ask,
    SelectEdit,
    PostProcess,
}

impl Slot {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    fn index(self) -> usize {
        match self {
            Slot::Dictation => 0,
            Slot::Ask => 1,
            Slot::SelectEdit => 2,
            Slot::PostProcess => 3,
        }
    }
}

/// When a hotkey counts as pressed, and what it reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Fires once when the modifiers are let go, if nothing else was pressed
    /// meanwhile (quick ask, and dictation in the toggle mode).
    OnRelease,
    /// Reports the press when all its modifiers are held, and the release
    /// (or a cancellation) when it ends: push to talk.
    Hold,
}

impl Trigger {
    /// The signals of `signal` that reach the handler; `None` is dropped.
    fn pass(self, signal: Signal) -> Option<Signal> {
        match (self, signal) {
            (Trigger::OnRelease, Signal::Released) => Some(signal),
            (Trigger::Hold, _) => Some(signal),
            _ => None,
        }
    }
}

/// A change of a hotkey of modifiers alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// All its modifiers are held, and nothing else
    Pressed,
    /// Its modifiers were let go, nothing else pressed meanwhile
    Released,
    /// Another key, or a release the hook missed, ended it while it was held
    Cancelled,
}

/// Follows the keys going down and up and tells what the hotkey does.
#[derive(Debug, Default)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct Chord {
    want: u8,
    held: u8,
    /// All the hotkey's modifiers are down, and only they
    active: bool,
    /// Something else was pressed: nothing fires until all are let go
    spoiled: bool,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl Chord {
    fn new(want: Modifiers) -> Self {
        Self {
            want: want.0,
            ..Self::default()
        }
    }

    /// A modifier went down or up.
    fn modifier(&mut self, bit: u8, down: bool) -> Option<Signal> {
        if down {
            self.held |= bit;
            if self.held & !self.want != 0 {
                // Something besides the hotkey's keys is down
                return self.spoil();
            }
            if self.held == self.want && !self.active && !self.spoiled {
                self.active = true;
                return Some(Signal::Pressed);
            }
            return None;
        }

        if self.want & bit == 0 {
            // A modifier the hotkey doesn't use
            self.release(bit);
            return None;
        }
        // Once per press: the hotkey's other modifiers may still be let go
        let signal = self.take();
        self.release(bit);
        signal
    }

    /// Any other key went down.
    fn other_key(&mut self) -> Option<Signal> {
        if self.held != 0 {
            self.spoil()
        } else {
            None
        }
    }

    /// Modifiers the hook saw going down whose release it missed (the lock
    /// screen, say) are forgotten; that cancels the hotkey rather than fires
    /// it.
    fn forget(&mut self, released: u8) -> Option<Signal> {
        if self.held & released == 0 {
            return None;
        }
        let signal = self.active.then_some(Signal::Cancelled);
        self.active = false;
        self.held &= !released;
        if self.held == 0 {
            self.spoiled = false;
        }
        signal
    }

    /// The hotkey was being held: it ends now (a clean release, or a
    /// cancellation if something spoiled it).
    fn take(&mut self) -> Option<Signal> {
        if !self.active {
            return None;
        }
        self.active = false;
        Some(if self.spoiled {
            Signal::Cancelled
        } else {
            Signal::Released
        })
    }

    fn release(&mut self, bit: u8) {
        self.held &= !bit;
        if self.held == 0 {
            self.active = false;
            self.spoiled = false;
        }
    }

    fn spoil(&mut self) -> Option<Signal> {
        let was_active = std::mem::take(&mut self.active);
        self.spoiled = true;
        was_active.then_some(Signal::Cancelled)
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{Chord, Modifiers, Signal, Slot, Trigger};
    use std::sync::mpsc::{self, Sender};
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
        WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
    };

    const VK_SHIFT: u32 = 0x10;
    const VK_CONTROL: u32 = 0x11;
    const VK_MENU: u32 = 0x12;
    const VK_LWIN: u32 = 0x5B;
    const VK_RWIN: u32 = 0x5C;
    const VK_LSHIFT: u32 = 0xA0;
    const VK_RSHIFT: u32 = 0xA1;
    const VK_LCONTROL: u32 = 0xA2;
    const VK_RCONTROL: u32 = 0xA3;
    const VK_LMENU: u32 = 0xA4;
    const VK_RMENU: u32 = 0xA5;

    const SLOTS: usize = 4;

    /// One slot's hotkey: its chord, what it reports and where its signals go
    struct Binding {
        chord: Chord,
        trigger: Trigger,
        events: Sender<Signal>,
        /// Hide left Alt from the app in front: a lone Alt press opens its
        /// menu (or focuses its toolbar) in Windows, and that would take the
        /// focus away from the field being dictated into. Right Alt stays as
        /// it is, so AltGr keeps typing.
        hide_alt: bool,
    }

    static BINDINGS: Mutex<[Option<Binding>; SLOTS]> = Mutex::new([None, None, None, None]);
    /// The thread that owns the hook and runs its message loop; holding the
    /// lock also keeps two starts or stops from mixing
    static HOOK_THREAD: Mutex<Option<u32>> = Mutex::new(None);

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn modifier_bit(vk: u32) -> Option<u8> {
        use super::{ALT, CTRL, SHIFT, WIN};
        match vk {
            VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Some(CTRL),
            VK_SHIFT | VK_LSHIFT | VK_RSHIFT => Some(SHIFT),
            VK_MENU | VK_LMENU | VK_RMENU => Some(ALT),
            VK_LWIN | VK_RWIN => Some(WIN),
            _ => None,
        }
    }

    fn is_down(vk: u32) -> bool {
        (unsafe { GetAsyncKeyState(vk as i32) } as u16) & 0x8000 != 0
    }

    /// The modifiers that aren't physically down now
    fn released() -> u8 {
        use super::{ALT, CTRL, SHIFT, WIN};
        let mut up = 0;
        if !is_down(VK_CONTROL) {
            up |= CTRL;
        }
        if !is_down(VK_SHIFT) {
            up |= SHIFT;
        }
        if !is_down(VK_MENU) {
            up |= ALT;
        }
        if !is_down(VK_LWIN) && !is_down(VK_RWIN) {
            up |= WIN;
        }
        up
    }

    /// Runs for every key event in the system: a little bookkeeping, and the
    /// event goes on — except a lone Alt, which the app in front never sees.
    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            let info = &*(lparam as *const KBDLLHOOKSTRUCT);
            let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            // Keys simulated by programs (Typr's own copy shortcut too) don't
            // count, nor does the Ctrl that AltGr sends along with right Alt
            let fake_ctrl = info.vkCode == VK_LCONTROL && info.scanCode & 0x200 != 0;
            if info.flags & LLKHF_INJECTED == 0 && !fake_ctrl {
                let bit = modifier_bit(info.vkCode);
                // The state of the other keys is current inside the hook
                let released = released() & !bit.unwrap_or(0);
                let mut hide = false;
                let mut bindings = lock(&BINDINGS);
                for binding in bindings.iter_mut().flatten() {
                    if binding.hide_alt && info.vkCode == VK_LMENU {
                        hide = true;
                    }
                    let chord = &mut binding.chord;
                    let signal = match chord.forget(released) {
                        Some(signal) => Some(signal),
                        None => match bit {
                            Some(bit) => chord.modifier(bit, down),
                            None if down => chord.other_key(),
                            None => None,
                        },
                    };
                    if let Some(signal) = signal.and_then(|signal| binding.trigger.pass(signal)) {
                        let _ = binding.events.send(signal);
                    }
                }
                drop(bindings);
                if hide {
                    // The chord saw the key; the window in front doesn't
                    return 1;
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
    }

    /// Installs the hook on a thread of its own; returns that thread's id.
    fn install_hook() -> Result<u32, String> {
        let (ready, started) = mpsc::channel::<Result<u32, String>>();
        std::thread::Builder::new()
            .name("keyboard-hook".to_string())
            .spawn(move || unsafe {
                let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), GetModuleHandleW(std::ptr::null()), 0);
                if hook.is_null() {
                    let _ = ready.send(Err("Windows refused the keyboard hook".to_string()));
                    return;
                }
                let _ = ready.send(Ok(GetCurrentThreadId()));
                log::debug!("Keyboard hook installed");
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                UnhookWindowsHookEx(hook);
                log::debug!("Keyboard hook removed");
            })
            .map_err(|e| format!("Failed to start the keyboard hook: {}", e))?;
        started
            .recv()
            .unwrap_or_else(|_| Err("The keyboard hook stopped unexpectedly".to_string()))
    }

    /// Clears a slot; the hook goes once no slot is left. Takes the
    /// `HOOK_THREAD` guard the caller holds.
    fn clear(slot: usize, hook_thread: &mut Option<u32>) {
        let unused = {
            let mut bindings = lock(&BINDINGS);
            // Dropping the sender ends the handler thread
            bindings[slot] = None;
            bindings.iter().all(Option::is_none)
        };
        if unused {
            if let Some(thread) = hook_thread.take() {
                unsafe {
                    PostThreadMessageW(thread, WM_QUIT, 0, 0);
                }
            }
        }
    }

    pub fn start(
        slot: Slot,
        modifiers: Modifiers,
        trigger: Trigger,
        handler: Box<dyn Fn(Signal) + Send>,
    ) -> Result<(), String> {
        let index = slot.index();
        let mut hook_thread = lock(&HOOK_THREAD);
        clear(index, &mut hook_thread);

        // The handler runs on its own thread, never inside the hook
        let (events, received) = mpsc::channel::<Signal>();
        std::thread::Builder::new()
            .name("modifier-hotkey".to_string())
            .spawn(move || {
                while let Ok(signal) = received.recv() {
                    handler(signal);
                }
            })
            .map_err(|e| format!("Failed to start the hotkey: {}", e))?;
        lock(&BINDINGS)[index] = Some(Binding {
            chord: Chord::new(modifiers),
            trigger,
            events,
            // Only a lone Alt needs hiding; other modifiers do not open menus
            hide_alt: modifiers.0 == super::ALT,
        });

        if hook_thread.is_none() {
            match install_hook() {
                Ok(thread) => *hook_thread = Some(thread),
                Err(e) => {
                    clear(index, &mut hook_thread);
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    pub fn stop(slot: Slot) {
        let mut hook_thread = lock(&HOOK_THREAD);
        clear(slot.index(), &mut hook_thread);
    }

    /// A key that never reached the hook (Escape cancelling a recording went
    /// to its own hook): any held hotkey counts itself spoiled.
    pub fn note_other_key() {
        let mut bindings = lock(&BINDINGS);
        for binding in bindings.iter_mut().flatten() {
            if let Some(signal) = binding.chord.other_key().and_then(|signal| binding.trigger.pass(signal)) {
                let _ = binding.events.send(signal);
            }
        }
    }

    /// True while a lone left Alt hotkey is held and hidden from the app in
    /// front, so synthetic input must not release or re-press `VK_LMENU`.
    pub fn is_left_alt_hidden() -> bool {
        let bindings = lock(&BINDINGS);
        bindings
            .iter()
            .flatten()
            .any(|b| b.hide_alt && (b.chord.held & super::ALT != 0))
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::{Modifiers, Signal, Slot, Trigger};

    pub fn start(
        _slot: Slot,
        _modifiers: Modifiers,
        _trigger: Trigger,
        _handler: Box<dyn Fn(Signal) + Send>,
    ) -> Result<(), String> {
        Err("A hotkey of modifier keys alone works on Windows only".to_string())
    }

    pub fn stop(_slot: Slot) {}

    pub fn note_other_key() {}

    pub fn is_left_alt_hidden() -> bool {
        false
    }
}

/// Makes `modifiers` the hotkey of `slot`: `handler` gets its signals, one
/// per change. Replaces the slot's hotkey.
pub fn start(
    slot: Slot,
    modifiers: Modifiers,
    trigger: Trigger,
    handler: impl Fn(Signal) + Send + 'static,
) -> Result<(), String> {
    imp::start(slot, modifiers, trigger, Box::new(handler))
}

/// Removes the hotkey of `slot`, and the hook if no other is left.
pub fn stop(slot: Slot) {
    imp::stop(slot);
}

/// Removes every hotkey of modifiers alone and the hook.
pub fn stop_all() {
    imp::stop(Slot::Dictation);
    imp::stop(Slot::Ask);
    imp::stop(Slot::SelectEdit);
    imp::stop(Slot::PostProcess);
}

/// A key was consumed for something else (Escape cancelling a recording went
/// to its own hook): a hotkey of modifiers alone that is held counts itself
/// spoiled, so letting its keys go doesn't fire it.
pub fn note_other_key() {
    imp::note_other_key();
}

/// True while a lone left Alt hotkey is held and hidden from the app in front.
pub fn is_left_alt_hidden() -> bool {
    imp::is_left_alt_hidden()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl_alt() -> Chord {
        Chord::new(Modifiers::parse("Ctrl+Alt").unwrap())
    }

    #[test]
    fn test_parse() {
        assert_eq!(Modifiers::parse("Ctrl+Alt"), Some(Modifiers(CTRL | ALT)));
        assert_eq!(Modifiers::parse("Ctrl+Shift+Alt"), Some(Modifiers(CTRL | SHIFT | ALT)));
        assert_eq!(Modifiers::parse("Super+Shift"), Some(Modifiers(WIN | SHIFT)));
        assert_eq!(Modifiers::parse("Ctrl"), None);
        assert_eq!(Modifiers::parse("Ctrl+Ctrl"), None);
        assert_eq!(Modifiers::parse("Ctrl+Alt+KeyC"), None);
        assert_eq!(Modifiers::parse("MouseBack"), None);
        // One modifier is a hotkey on its own for the dictation slot
        assert_eq!(Modifiers::parse_alone("Ctrl"), Some(Modifiers(CTRL)));
        assert_eq!(Modifiers::parse_alone("Alt"), Some(Modifiers(ALT)));
        assert_eq!(Modifiers::parse_alone("Ctrl+Alt"), Some(Modifiers(CTRL | ALT)));
        assert_eq!(Modifiers::parse_alone("Ctrl+Ctrl"), None);
        assert_eq!(Modifiers::parse_alone("Ctrl+Alt+KeyC"), None);
        assert_eq!(Modifiers::parse_alone(""), None);
        // The Windows key alone belongs to the Start menu
        assert_eq!(Modifiers::parse_alone("Super"), None);
        assert_eq!(Modifiers::parse_alone("Win"), None);
        assert_eq!(Modifiers::parse_alone("Super+Shift"), Some(Modifiers(WIN | SHIFT)));
        assert_eq!(Modifiers::parse_alone("Ctrl+Super"), Some(Modifiers(CTRL | WIN)));
    }

    #[test]
    fn test_fires_when_let_go() {
        let mut chord = ctrl_alt();
        assert_eq!(chord.modifier(CTRL, true), None);
        assert_eq!(chord.modifier(ALT, true), Some(Signal::Pressed));
        // Held keys repeat
        assert_eq!(chord.modifier(ALT, true), None);
        assert_eq!(chord.modifier(ALT, false), Some(Signal::Released));
        // Once per press
        assert_eq!(chord.modifier(CTRL, false), None);
        // And again next time (Alt alone doesn't complete the chord)
        assert_eq!(chord.modifier(ALT, true), None);
        assert_eq!(chord.modifier(CTRL, true), Some(Signal::Pressed));
        assert_eq!(chord.modifier(CTRL, false), Some(Signal::Released));
        assert_eq!(chord.modifier(ALT, false), None);
    }

    #[test]
    fn test_another_key_cancels() {
        let mut chord = ctrl_alt();
        chord.modifier(CTRL, true);
        chord.modifier(ALT, true);
        // Ctrl+Alt+Delete
        assert_eq!(chord.other_key(), Some(Signal::Cancelled));
        assert_eq!(chord.modifier(ALT, false), None);
        assert_eq!(chord.modifier(CTRL, false), None);
        // All let go: the next press works
        chord.modifier(CTRL, true);
        chord.modifier(ALT, true);
        assert_eq!(chord.modifier(CTRL, false), Some(Signal::Released));
    }

    #[test]
    fn test_another_modifier_cancels() {
        let mut chord = ctrl_alt();
        chord.modifier(CTRL, true);
        chord.modifier(SHIFT, true);
        chord.modifier(ALT, true);
        chord.modifier(SHIFT, false);
        assert_eq!(chord.modifier(ALT, false), None);
        assert_eq!(chord.modifier(CTRL, false), None);
    }

    #[test]
    fn test_one_modifier_alone_does_nothing() {
        let mut chord = ctrl_alt();
        chord.modifier(CTRL, true);
        assert_eq!(chord.modifier(CTRL, false), None);
    }

    #[test]
    fn test_a_single_modifier_is_a_hotkey() {
        let mut chord = Chord::new(Modifiers::parse_alone("Alt").unwrap());
        assert_eq!(chord.modifier(ALT, true), Some(Signal::Pressed));
        assert_eq!(chord.modifier(ALT, false), Some(Signal::Released));
        // A tap of the other Alt does the same; both are the same key
        assert_eq!(chord.modifier(ALT, true), Some(Signal::Pressed));
        // Another key spoils it
        assert_eq!(chord.other_key(), Some(Signal::Cancelled));
        assert_eq!(chord.modifier(ALT, false), None);
    }

    #[test]
    fn test_a_missed_release_is_forgotten() {
        let mut chord = ctrl_alt();
        // Ctrl went down, then the lock screen took its release
        chord.modifier(CTRL, true);
        assert_eq!(chord.forget(CTRL), None);
        chord.modifier(ALT, true);
        chord.modifier(CTRL, true);
        assert_eq!(chord.modifier(ALT, false), Some(Signal::Released));
    }

    #[test]
    fn test_a_missed_release_while_held_cancels() {
        let mut chord = ctrl_alt();
        chord.modifier(CTRL, true);
        chord.modifier(ALT, true);
        assert_eq!(chord.forget(ALT), Some(Signal::Cancelled));
        // All up and forgotten: the next press works
        chord.forget(CTRL);
        chord.modifier(CTRL, true);
        chord.modifier(ALT, true);
        assert_eq!(chord.modifier(ALT, false), Some(Signal::Released));
    }

    #[test]
    fn test_trigger_drops_what_it_does_not_report() {
        // Quick ask fires once, when let go
        assert_eq!(Trigger::OnRelease.pass(Signal::Pressed), None);
        assert_eq!(Trigger::OnRelease.pass(Signal::Released), Some(Signal::Released));
        assert_eq!(Trigger::OnRelease.pass(Signal::Cancelled), None);
        // Push to talk reports every change
        assert_eq!(Trigger::Hold.pass(Signal::Pressed), Some(Signal::Pressed));
        assert_eq!(Trigger::Hold.pass(Signal::Released), Some(Signal::Released));
        assert_eq!(Trigger::Hold.pass(Signal::Cancelled), Some(Signal::Cancelled));
    }
}
