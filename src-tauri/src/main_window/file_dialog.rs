//! Native Win32 open-file dialog for importing audio into History.

/// Builds a double-NUL-terminated Win32 filter string for audio uploads.
pub fn audio_filter_utf16(language: &str) -> Vec<u16> {
    let audio_label = if language == "ru" { "Аудиофайлы" } else { "Audio files" };
    let all_label = if language == "ru" { "Все файлы" } else { "All files" };
    let spec = format!(
        "{}\0*.wav;*.flac;*.mp3;*.mpeg;*.mpga;*.m4a;*.mp4;*.ogg;*.oga;*.opus;*.webm\0{}\0*.*\0\0",
        audio_label, all_label
    );
    spec.encode_utf16().collect()
}

#[cfg(target_os = "windows")]
mod imp {
    use std::path::PathBuf;
    use std::ptr;

    use windows_sys::Win32::Foundation::{HWND, S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };

    use super::audio_filter_utf16;

    struct ComGuard(bool);

    impl ComGuard {
        fn enter_sta() -> Self {
            let hr = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            Self(hr == S_OK || hr == S_FALSE)
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Opens the standard Windows file picker filtered to supported audio formats.
    /// Must be called on the thread that owns `owner_hwnd` (or with `None`) so
    /// Win32 modality and STA COM initialization remain safe.
    pub fn pick_audio_file(owner_hwnd: Option<isize>, language: &str) -> Option<PathBuf> {
        let _com = ComGuard::enter_sta();
        let title_str = if language == "ru" {
            "Выберите аудиофайл"
        } else {
            "Select an audio file"
        };
        let filter = audio_filter_utf16(language);
        let title = wide_z(title_str);
        let mut path_buf = vec![0u16; 4096];

        let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner_hwnd.unwrap_or(0) as HWND;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = path_buf.as_mut_ptr();
        ofn.nMaxFile = path_buf.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

        let ok = unsafe { GetOpenFileNameW(&mut ofn) } != 0;
        if !ok {
            return None;
        }
        let len = path_buf.iter().position(|&c| c == 0).unwrap_or(path_buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&path_buf[..len])))
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use std::path::PathBuf;

    pub fn pick_audio_file(_owner_hwnd: Option<isize>, _language: &str) -> Option<PathBuf> {
        None
    }
}

pub use imp::pick_audio_file;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_ends_with_double_nul_and_lists_formats() {
        let utf16 = audio_filter_utf16("en");
        assert!(utf16.len() >= 2);
        assert_eq!(&utf16[utf16.len() - 2..], &[0, 0]);
        let text = String::from_utf16_lossy(&utf16);
        assert!(text.contains("Audio files\0*.wav;*.flac;*.mp3"));
        assert!(String::from_utf16_lossy(&audio_filter_utf16("ru")).contains("Аудиофайлы"));
    }
}
