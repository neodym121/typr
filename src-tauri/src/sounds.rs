//! Short cues at the steps of a recording: one when it starts, one when it
//! ends, one when it is thrown away (`sounds` in Basics).
//!
//! The WAV files in `src-tauri/sounds` are embedded into the executable, so
//! nothing is read from disk or shipped beside it. They play at 30% of their
//! recorded volume. On Windows the system's `PlaySound` plays them
//! asynchronously; other platforms stay silent.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Whether the cues may play at all (Basics → Sounds)
static ENABLED: AtomicBool = AtomicBool::new(true);

/// The share of the recorded volume the cues play at
const VOLUME: f32 = 0.3;

/// A cue at one step of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// The recording began
    Start,
    /// The recording ended and is transcribed
    Stop,
    /// The recording was thrown away
    Cancel,
}

impl Sound {
    /// The WAV file as it is on disk, 44.1 kHz 16-bit stereo
    #[cfg_attr(not(windows), allow(dead_code))]
    fn file(self) -> &'static [u8] {
        match self {
            Sound::Start => include_bytes!("../sounds/start.wav"),
            Sound::Stop => include_bytes!("../sounds/stop.wav"),
            Sound::Cancel => include_bytes!("../sounds/cancel.wav"),
        }
    }

    /// The WAV file packed into the binary, its samples at `VOLUME`
    fn wav(self) -> &'static [u8] {
        static START: OnceLock<Vec<u8>> = OnceLock::new();
        static STOP: OnceLock<Vec<u8>> = OnceLock::new();
        static CANCEL: OnceLock<Vec<u8>> = OnceLock::new();
        let cache = match self {
            Sound::Start => &START,
            Sound::Stop => &STOP,
            Sound::Cancel => &CANCEL,
        };
        cache.get_or_init(|| at_volume(self.file(), VOLUME))
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn name(self) -> &'static str {
        match self {
            Sound::Start => "start",
            Sound::Stop => "stop",
            Sound::Cancel => "cancel",
        }
    }
}

/// A copy of `wav` with every 16-bit PCM sample scaled by `volume`. Other
/// encodings and files that aren't a RIFF/WAVE are returned unchanged.
fn at_volume(wav: &[u8], volume: f32) -> Vec<u8> {
    let mut out = wav.to_vec();
    let Some((fmt, fmt_end)) = chunk(wav, b"fmt ") else {
        return out;
    };
    if fmt_end - fmt < 16 {
        return out;
    }
    let format = u16::from_le_bytes([wav[fmt], wav[fmt + 1]]);
    let bits = u16::from_le_bytes([wav[fmt + 14], wav[fmt + 15]]);
    if format != 1 || bits != 16 {
        return out;
    }
    let Some((start, end)) = chunk(wav, b"data") else {
        return out;
    };
    for sample in out[start..end].chunks_exact_mut(2) {
        let value = i16::from_le_bytes([sample[0], sample[1]]);
        let quieter = (value as f32 * volume).round() as i16;
        sample.copy_from_slice(&quieter.to_le_bytes());
    }
    out
}

/// Where the body of the first `id` chunk is: (start, end) in `wav`.
fn chunk(wav: &[u8], id: &[u8; 4]) -> Option<(usize, usize)> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    while pos + 8 <= wav.len() {
        let size = u32::from_le_bytes(wav[pos + 4..pos + 8].try_into().ok()?) as usize;
        let start = pos + 8;
        let end = start.checked_add(size)?;
        if end > wav.len() {
            return None;
        }
        if &wav[pos..pos + 4] == id {
            return Some((start, end));
        }
        // Chunks are padded to an even length
        pos = end + (size & 1);
    }
    None
}

/// Turns the cues on or off.
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::SeqCst);
}

/// Plays `sound` unless the cues are switched off. It never blocks: the
/// system plays the WAV from memory, and a new sound replaces the one still
/// playing (a start cue cut short by a quick stop is expected).
pub fn play(sound: Sound) {
    if !ENABLED.load(Ordering::SeqCst) {
        return;
    }
    play_now(sound);
}

#[cfg(windows)]
fn play_now(sound: Sound) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    // The WAV bytes are in the binary and never freed, so they outlive the
    // asynchronous playback
    let wav = sound.wav();
    let played = unsafe {
        PlaySoundW(wav.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT)
    };
    if played == 0 {
        log::warn!("The '{}' sound didn't play", sound.name());
    }
}

#[cfg(not(windows))]
fn play_now(_sound: Sound) {
    // The cues are Windows-only for now, like the indicator and Quick Ask
}

#[cfg(test)]
mod tests {
    use super::{at_volume, chunk, Sound, VOLUME};

    #[test]
    fn every_sound_is_a_riff_wave() {
        for sound in [Sound::Start, Sound::Stop, Sound::Cancel] {
            let wav = sound.wav();
            assert!(wav.len() > 44, "{} is empty", sound.name());
            assert_eq!(&wav[0..4], b"RIFF", "{} is not a RIFF file", sound.name());
            assert_eq!(&wav[8..12], b"WAVE", "{} is not a WAVE file", sound.name());
        }
    }

    #[test]
    fn the_cues_play_at_the_chosen_volume() {
        for sound in [Sound::Start, Sound::Stop, Sound::Cancel] {
            let full = sound.file();
            let quiet = sound.wav();
            assert_eq!(quiet.len(), full.len(), "{} changed its size", sound.name());
            let ratio = peak(full) as f32 / peak(quiet) as f32;
            assert!((ratio - 1.0 / VOLUME).abs() < 0.01, "{} plays at {:.0}%", sound.name(), 100.0 / ratio);
        }
    }

    #[test]
    fn a_file_that_is_not_a_wave_is_left_alone() {
        let bytes = b"not a wave file at all";
        assert_eq!(at_volume(bytes, 0.5), bytes.as_slice());
        assert_eq!(chunk(bytes, b"data"), None);
    }

    /// The loudest sample in the file's data chunk
    fn peak(wav: &[u8]) -> i32 {
        let (start, end) = chunk(wav, b"data").expect("a data chunk");
        wav[start..end]
            .chunks_exact(2)
            .map(|sample| (i16::from_le_bytes([sample[0], sample[1]]) as i32).abs())
            .max()
            .unwrap_or(0)
    }
}
