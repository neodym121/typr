//! Native History audio player backed by `cpal` and `audio::decode_audio`.
//!
//! Replaces WebView's `<audio>` element with lock-free realtime sample
//! streaming, exact play/pause/resume/seek control, and automatic resampling
//! to the system output device's sample rate.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat};

use crate::audio::{self, DecodedAudio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackSnapshot {
    pub entry_id: Option<u64>,
    pub state: PlaybackState,
    pub current_secs: f32,
    pub duration_secs: f32,
}

impl Default for PlaybackSnapshot {
    fn default() -> Self {
        Self {
            entry_id: None,
            state: PlaybackState::Stopped,
            current_secs: 0.0,
            duration_secs: 0.0,
        }
    }
}

const FRAME_MASK: u64 = (1u64 << 48) - 1;

fn pack_state(gen: u16, pos: usize) -> u64 {
    ((gen as u64) << 48) | ((pos as u64) & FRAME_MASK)
}

fn unpack_state(packed: u64) -> (u16, usize) {
    ((packed >> 48) as u16, (packed & FRAME_MASK) as usize)
}

struct SharedTrack {
    entry_id: u64,
    /// Mono (stored_channels == 1) or stereo interleaved (stored_channels == 2)
    /// PCM samples already resampled to `out_rate`.
    samples: Vec<f32>,
    stored_channels: u16,
    out_rate: u32,
    total_frames: usize,
    duration_secs: f32,
    /// Packs 16-bit seek generation + 48-bit frame index cleanly for atomic
    /// lock-free coordination between `seek()` and the WASAPI callback thread.
    state: AtomicU64,
    paused: AtomicBool,
    finished: AtomicBool,
}

#[allow(dead_code)]
struct SendStream(cpal::Stream);

// `cpal::Stream` is only ever owned, controlled, and dropped behind `AudioPlayer`
// on a single owning thread (or mutex), never shared across threads concurrently.
unsafe impl Send for SendStream {}

struct ActivePlayback {
    track: Arc<SharedTrack>,
    _stream: SendStream,
}

/// Drives History recording playback on the default audio output device.
pub struct AudioPlayer {
    active: Option<ActivePlayback>,
    on_ended: Arc<dyn Fn() + Send + Sync>,
}

impl AudioPlayer {
    pub fn new(on_ended: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            active: None,
            on_ended: Arc::new(on_ended),
        }
    }

    pub fn play(
        &mut self,
        entry_id: u64,
        ext_hint: Option<&str>,
        bytes: &[u8],
    ) -> Result<PlaybackSnapshot, String> {
        self.stop();

        let decoded = audio::decode_audio(ext_hint, bytes)?;
        let duration_secs = decoded.duration_secs();
        if decoded.samples.is_empty() || duration_secs <= 0.0 {
            return Err("The recording has no audio to play".to_string());
        }

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No audio output device is available".to_string())?;
        let config = device
            .default_output_config()
            .map_err(|e| format!("Failed to read output device format: {}", e))?;

        let out_rate = config.sample_rate().0.max(1);
        let out_channels = config.channels().max(1);
        let sample_format = config.sample_format();
        let (samples, stored_channels, total_frames) = prepare_track_pcm(&decoded, out_rate);

        let track = Arc::new(SharedTrack {
            entry_id,
            samples,
            stored_channels,
            out_rate,
            total_frames,
            duration_secs,
            state: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });

        let stream_track = Arc::clone(&track);
        let ended_cb = Arc::clone(&self.on_ended);
        let stream_cfg = config.config();
        let err_cb = |e| log::error!("History audio playback error: {}", e);

        let stream = match sample_format {
            SampleFormat::F32 => device.build_output_stream(
                &stream_cfg,
                move |out: &mut [f32], _| {
                    write_output(out, out_channels, &stream_track, &*ended_cb);
                },
                err_cb,
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                &stream_cfg,
                move |out: &mut [i16], _| {
                    write_output(out, out_channels, &stream_track, &*ended_cb);
                },
                err_cb,
                None,
            ),
            SampleFormat::U16 => device.build_output_stream(
                &stream_cfg,
                move |out: &mut [u16], _| {
                    write_output(out, out_channels, &stream_track, &*ended_cb);
                },
                err_cb,
                None,
            ),
            other => {
                return Err(format!("Unsupported output sample format: {:?}", other));
            }
        }
        .map_err(|e| format!("Failed to open audio output: {}", e))?;

        stream
            .play()
            .map_err(|e| format!("Failed to start audio playback: {}", e))?;

        self.active = Some(ActivePlayback {
            track,
            _stream: SendStream(stream),
        });
        Ok(self.snapshot())
    }

    pub fn toggle_pause(&mut self) -> PlaybackSnapshot {
        if let Some(active) = &self.active {
            let track = &active.track;
            if track.finished.load(Ordering::Acquire) {
                let _ = track.state.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    let (gen, _) = unpack_state(cur);
                    Some(pack_state(gen.wrapping_add(1), 0))
                });
                track.finished.store(false, Ordering::Release);
                track.paused.store(false, Ordering::Release);
            } else {
                let was_paused = track.paused.load(Ordering::Acquire);
                track.paused.store(!was_paused, Ordering::Release);
            }
        }
        self.snapshot()
    }

    pub fn pause(&mut self) {
        if let Some(active) = &self.active {
            active.track.paused.store(true, Ordering::Release);
        }
    }

    pub fn seek(&mut self, secs: f32) -> PlaybackSnapshot {
        if let Some(active) = &self.active {
            let track = &active.track;
            let frame = seek_frame_for_secs(secs, track.out_rate, track.total_frames);
            // Update cursor+generation BEFORE clearing finished so the audio
            // thread never observes finished == false with the stale end offset.
            let _ = track.state.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                let (gen, _) = unpack_state(cur);
                Some(pack_state(gen.wrapping_add(1), frame))
            });
            track.finished.store(frame >= track.total_frames, Ordering::Release);
        }
        self.snapshot()
    }

    pub fn stop(&mut self) {
        self.active = None;
    }

    pub fn entry_id(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.track.entry_id)
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        let Some(active) = &self.active else {
            return PlaybackSnapshot::default();
        };
        snapshot_for(&active.track)
    }
}

fn snapshot_for(track: &SharedTrack) -> PlaybackSnapshot {
    let finished = track.finished.load(Ordering::Acquire);
    let paused = track.paused.load(Ordering::Acquire);
    let (_, pos) = unpack_state(track.state.load(Ordering::Acquire));
    let pos = pos.min(track.total_frames);
    let state = if finished {
        PlaybackState::Stopped
    } else if paused {
        PlaybackState::Paused
    } else {
        PlaybackState::Playing
    };
    let current_secs = if finished {
        0.0
    } else {
        (pos as f32 / track.out_rate as f32).min(track.duration_secs)
    };
    PlaybackSnapshot {
        entry_id: Some(track.entry_id),
        state,
        current_secs,
        duration_secs: track.duration_secs,
    }
}

pub(crate) fn seek_frame_for_secs(secs: f32, out_rate: u32, total_frames: usize) -> usize {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    let frame = (secs * out_rate as f32).round() as usize;
    frame.min(total_frames)
}

/// Resamples `decoded` into mono or stereo `f32` PCM at `out_rate` for lock-free
/// realtime playback. Returns `(samples, stored_channels, total_frames)`.
pub(crate) fn prepare_track_pcm(decoded: &DecodedAudio, out_rate: u32) -> (Vec<f32>, u16, usize) {
    let src_ch = usize::from(decoded.channels.max(1));
    let src_rate = decoded.sample_rate.max(1);
    if src_ch == 1 {
        let mono = audio::resample(&decoded.samples, src_rate, out_rate);
        let frames = mono.len();
        return (mono, 1, frames);
    }

    let left_in: Vec<f32> = decoded.samples.iter().step_by(src_ch).copied().collect();
    let right_in: Vec<f32> = decoded
        .samples
        .iter()
        .skip(1)
        .step_by(src_ch)
        .copied()
        .collect();
    let left = audio::resample(&left_in, src_rate, out_rate);
    let right = audio::resample(&right_in, src_rate, out_rate);
    let frames = left.len().min(right.len());
    let mut interleaved = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        interleaved.push(left[i]);
        interleaved.push(right[i]);
    }
    (interleaved, 2, frames)
}

fn write_output<T>(
    out: &mut [T],
    out_channels: u16,
    track: &SharedTrack,
    on_ended: &(impl Fn() + ?Sized),
) where
    T: Sample + FromSample<f32>,
{
    let ch = usize::from(out_channels.max(1));
    if track.paused.load(Ordering::Acquire) || track.finished.load(Ordering::Acquire) {
        out.fill(T::EQUILIBRIUM);
        return;
    }

    let packed = track.state.load(Ordering::Acquire);
    let (gen, pos) = unpack_state(packed);
    let total = track.total_frames;
    let frames_requested = out.len() / ch;
    let avail = total.saturating_sub(pos);
    let frames_to_write = frames_requested.min(avail);

    if track.stored_channels == 1 {
        for (i, frame) in out.chunks_mut(ch).take(frames_to_write).enumerate() {
            let s = T::from_sample(track.samples[pos + i]);
            frame.fill(s);
        }
    } else {
        for (i, frame) in out.chunks_mut(ch).take(frames_to_write).enumerate() {
            let base = (pos + i) * 2;
            let l = track.samples[base];
            let r = track.samples[base + 1];
            if ch == 1 {
                frame[0] = T::from_sample((l + r) * 0.5);
            } else {
                frame[0] = T::from_sample(l);
                frame[1] = T::from_sample(r);
                if ch > 2 {
                    let mid = T::from_sample((l + r) * 0.5);
                    for extra in &mut frame[2..] {
                        *extra = mid;
                    }
                }
            }
        }
    }

    let written_samples = frames_to_write * ch;
    if written_samples < out.len() {
        out[written_samples..].fill(T::EQUILIBRIUM);
    }

    let next_packed = pack_state(gen, pos + frames_to_write);
    // Only finish if no concurrent seek bumped the generation mid-callback.
    if track
        .state
        .compare_exchange(packed, next_packed, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
        && avail <= frames_requested
        && !track.finished.swap(true, Ordering::AcqRel)
    {
        on_ended();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_mono_and_stereo_tracks_to_device_rate() {
        let mono = DecodedAudio {
            samples: vec![0.25; 16000],
            sample_rate: 16000,
            channels: 1,
        };
        let (pcm, ch, frames) = prepare_track_pcm(&mono, 48000);
        assert_eq!(ch, 1);
        assert_eq!(frames, 48000);
        assert_eq!(pcm.len(), 48000);

        let stereo = DecodedAudio {
            samples: [0.2f32, -0.2f32].repeat(8000),
            sample_rate: 16000,
            channels: 2,
        };
        let (spcm, sch, sframes) = prepare_track_pcm(&stereo, 32000);
        assert_eq!(sch, 2);
        assert_eq!(sframes, 16000);
        assert_eq!(spcm.len(), 32000);
        assert!((spcm[0] - 0.2).abs() < 1e-6);
        assert!((spcm[1] + 0.2).abs() < 1e-6);
    }

    #[test]
    fn output_mix_fills_and_notifies_on_completion() {
        let track = SharedTrack {
            entry_id: 7,
            samples: vec![0.5, -0.5, 0.25],
            stored_channels: 1,
            out_rate: 48000,
            total_frames: 3,
            duration_secs: 3.0 / 48000.0,
            state: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        };
        let ended = AtomicBool::new(false);
        let mut out = [99.0f32; 8]; // 4 stereo frames (only 3 available)
        write_output(&mut out, 2, &track, &|| ended.store(true, Ordering::SeqCst));

        assert_eq!(&out[..6], &[0.5, 0.5, -0.5, -0.5, 0.25, 0.25]);
        assert_eq!(&out[6..], &[0.0, 0.0]);
        assert!(ended.load(Ordering::SeqCst));
        assert_eq!(snapshot_for(&track).state, PlaybackState::Stopped);
        assert_eq!(snapshot_for(&track).current_secs, 0.0);
    }

    #[test]
    fn seek_clamps_to_track_bounds() {
        assert_eq!(seek_frame_for_secs(-1.0, 48000, 100_000), 0);
        assert_eq!(seek_frame_for_secs(f32::NAN, 48000, 100_000), 0);
        assert_eq!(seek_frame_for_secs(1.0, 48000, 100_000), 48_000);
        assert_eq!(seek_frame_for_secs(9.0, 48000, 100_000), 100_000);
    }
}
