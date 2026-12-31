//! Microphone capture with cpal into memory, and packing a recording as WAV
//! or FLAC for the cloud engines. Nothing is written to disk.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use hound::{SampleFormat, WavSpec, WavWriter};
use std::io::Cursor;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Whisper works on 16 kHz mono audio
pub const TARGET_SAMPLE_RATE: u32 = 16000;

/// An input device as Basics lists it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MicDevice {
    pub name: String,
    /// The system's default input
    pub is_default: bool,
}

/// The input devices, the system's default one marked.
pub fn list_microphones() -> Vec<MicDevice> {
    let host = cpal::default_host();
    let default = host.default_input_device().and_then(|device| device.name().ok());
    let devices = match host.input_devices() {
        Ok(devices) => devices,
        Err(e) => {
            log::error!("Failed to list input devices: {}", e);
            return Vec::new();
        }
    };
    devices
        .filter_map(|device| device.name().ok())
        .map(|name| MicDevice { is_default: default.as_ref() == Some(&name), name })
        .collect()
}

/// Audio captured by one recording, already mixed to mono and resampled to 16 kHz.
pub struct CapturedAudio {
    pub samples: Vec<f32>,
    pub duration_secs: f32,
    /// Peak absolute amplitude, 0.0..=1.0
    pub peak: f32,
}

/// A running capture and the format its samples come in.
struct Capture {
    /// Dropping it ends the capture and lets the device go
    stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
}

// cpal's stream isn't `Send` on every platform. The recorder sits behind a
// mutex shared by the hotkey and command threads, and the stream is only
// ever created and dropped under it, never used from two threads at once.
unsafe impl Send for Capture {}

/// Receives mono 16 kHz sample chunks while a recording runs (realtime ASR).
pub type AudioTap = mpsc::Sender<Vec<f32>>;

/// Converts interleaved input-device samples to mono 16 kHz chunks incrementally
/// without discontinuities between callbacks.
struct StreamingResampler {
    from: u32,
    to: u32,
    channels: usize,
    rem: Vec<f32>,
    mono: Vec<f32>,
    pos: f64,
}

impl StreamingResampler {
    fn new(from: u32, to: u32, channels: u16) -> Self {
        Self {
            from: from.max(1),
            to: to.max(1),
            channels: usize::from(channels.max(1)),
            rem: Vec::new(),
            mono: Vec::new(),
            pos: 0.0,
        }
    }

    fn push(&mut self, interleaved: &[f32]) -> Vec<f32> {
        if interleaved.is_empty() {
            return Vec::new();
        }
        if self.channels == 1 {
            self.mono.extend_from_slice(interleaved);
        } else {
            let mut slice = interleaved;
            if !self.rem.is_empty() {
                let need = self.channels - self.rem.len();
                let take = need.min(slice.len());
                self.rem.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if self.rem.len() == self.channels {
                    let sum: f32 = self.rem.iter().sum();
                    self.mono.push(sum / self.channels as f32);
                    self.rem.clear();
                }
            }
            let whole = slice.len() / self.channels * self.channels;
            for frame in slice[..whole].chunks_exact(self.channels) {
                let sum: f32 = frame.iter().sum();
                self.mono.push(sum / self.channels as f32);
            }
            if whole < slice.len() {
                self.rem.extend_from_slice(&slice[whole..]);
            }
        }

        if self.from == self.to {
            return std::mem::take(&mut self.mono);
        }
        if self.mono.len() < 2 {
            return Vec::new();
        }

        let step = f64::from(self.from) / f64::from(self.to);
        let max_pos = (self.mono.len() - 1) as f64;
        let est = ((max_pos - self.pos).max(0.0) / step) as usize + 1;
        let mut out = Vec::with_capacity(est);
        while self.pos < max_pos {
            let left = self.pos as usize;
            let frac = (self.pos - left as f64) as f32;
            let a = self.mono[left];
            let b = self.mono[left + 1];
            out.push(a + (b - a) * frac);
            self.pos += step;
        }
        let consume = (self.pos as usize).min(self.mono.len() - 1);
        if consume > 0 {
            self.mono.drain(..consume);
            self.pos -= consume as f64;
        }
        out
    }
}

/// Records from one microphone at a time.
#[derive(Default)]
pub struct AudioRecorder {
    /// What the device has delivered so far, its channels interleaved
    buffer: Arc<Mutex<Vec<f32>>>,
    capture: Option<Capture>,
}

impl AudioRecorder {
    /// Opens `microphone` (a device name; "default" or empty for the system's
    /// default input) and starts collecting its samples. A device that is
    /// gone falls back to the default one.
    pub fn start(&mut self, microphone: &str) -> Result<(), String> {
        self.start_with_tap(microphone, None)
    }

    /// Same as [`start`], optionally forwarding mono 16 kHz chunks to `tap`
    /// while recording.
    pub fn start_with_tap(&mut self, microphone: &str, tap: Option<AudioTap>) -> Result<(), String> {
        // A capture left running ends here, with whatever it collected
        self.capture = None;
        lock(&self.buffer).clear();

        let device = pick_device(microphone)?;
        let name = device.name().unwrap_or_else(|_| "<unknown>".to_string());
        // The device's own format: many refuse to record at 16 kHz directly,
        // the samples are converted once the recording ends
        let format = device
            .default_input_config()
            .map_err(|e| format!("Failed to get default input config for '{}': {}", name, e))?;
        log::info!(
            "Microphone '{}': {} Hz, {} channel(s), {:?}",
            name,
            format.sample_rate().0,
            format.channels(),
            format.sample_format()
        );

        let sink = Arc::clone(&self.buffer);
        let mut resampler = tap.as_ref().map(|_| {
            StreamingResampler::new(format.sample_rate().0, TARGET_SAMPLE_RATE, format.channels())
        });
        let stream = device
            .build_input_stream(
                &format.config(),
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    lock(&sink).extend_from_slice(data);
                    if let (Some(tx), Some(rs)) = (tap.as_ref(), resampler.as_mut()) {
                        let chunk = rs.push(data);
                        if !chunk.is_empty() {
                            let _ = tx.send(chunk);
                        }
                    }
                },
                |e| log::error!("Audio stream error: {}", e),
                None,
            )
            .map_err(|e| format!("Failed to open audio stream on '{}': {}", name, e))?;
        stream.play().map_err(|e| format!("Failed to start audio stream: {}", e))?;

        self.capture = Some(Capture { stream, sample_rate: format.sample_rate().0, channels: format.channels() });
        log::info!("Audio capture started");
        Ok(())
    }

    /// Stops capturing and returns what was recorded.
    pub fn stop(&mut self) -> Result<CapturedAudio, String> {
        let Some(Capture { stream, sample_rate, channels }) = self.capture.take() else {
            return Err("The microphone isn't recording".to_string());
        };
        drop(stream);
        let interleaved = std::mem::take(&mut *lock(&self.buffer));
        log::info!("Audio capture stopped, {} raw samples", interleaved.len());
        if interleaved.is_empty() {
            return Err(
                "No audio captured: the microphone delivered no data. Check the selected input device."
                    .to_string(),
            );
        }

        let mono = mix_to_mono(interleaved, channels);
        let sample_rate = sample_rate.max(1);
        let duration_secs = mono.len() as f32 / sample_rate as f32;
        let peak = mono.iter().map(|sample| sample.abs()).fold(0.0, f32::max);
        let samples = resample(&mono, sample_rate, TARGET_SAMPLE_RATE);
        log::info!(
            "Recorded {:.2} s, peak level {:.1} dBFS, {} samples at 16 kHz",
            duration_secs,
            to_dbfs(peak),
            samples.len()
        );
        Ok(CapturedAudio { samples, duration_secs, peak })
    }
}

/// The buffer shared with the audio callback. A panic elsewhere while it was
/// held leaves the samples usable, so a poisoned lock is taken over.
fn lock(buffer: &Mutex<Vec<f32>>) -> MutexGuard<'_, Vec<f32>> {
    buffer.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The device named `microphone`, or the default input for "default", an
/// empty name, or a device that isn't there any more.
fn pick_device(microphone: &str) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    let wanted = microphone.trim();
    if !wanted.is_empty() && wanted != "default" {
        let mut devices = host
            .input_devices()
            .map_err(|e| format!("Failed to list input devices: {}", e))?;
        if let Some(device) = devices.find(|device| device.name().is_ok_and(|name| name == wanted)) {
            return Ok(device);
        }
        log::warn!("Microphone '{}' not found, falling back to the default input device", wanted);
        return host.default_input_device().ok_or(format!(
            "Microphone '{}' not found and no default input device is available",
            wanted
        ));
    }
    host.default_input_device().ok_or_else(|| "No default input device found".to_string())
}

/// One sample per frame: the average of its channels.
pub fn mix_to_mono(interleaved: Vec<f32>, channels: u16) -> Vec<f32> {
    if channels <= 1 {
        return interleaved;
    }
    interleaved
        .chunks(usize::from(channels))
        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
        .collect()
}

/// Audio decoded into interleaved 32-bit float samples at its native sample rate.
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

impl DecodedAudio {
    pub fn duration_secs(&self) -> f32 {
        let ch = usize::from(self.channels.max(1));
        let rate = self.sample_rate.max(1) as f32;
        (self.samples.len() / ch) as f32 / rate
    }
}

/// How a recording is packed for a cloud service, and what an uploaded file
/// may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    Wav,
    /// Lossless and about half the size of WAV, so it uploads faster
    Flac,
    Mp3,
    M4a,
    Ogg,
    Webm,
}

impl AudioFormat {
    pub fn mime(self) -> &'static str {
        match self {
            AudioFormat::Wav => "audio/wav",
            AudioFormat::Flac => "audio/flac",
            AudioFormat::Mp3 => "audio/mpeg",
            AudioFormat::M4a => "audio/mp4",
            AudioFormat::Ogg => "audio/ogg",
            AudioFormat::Webm => "audio/webm",
        }
    }

    pub fn file_name(self) -> &'static str {
        match self {
            AudioFormat::Wav => "audio.wav",
            AudioFormat::Flac => "audio.flac",
            AudioFormat::Mp3 => "audio.mp3",
            AudioFormat::M4a => "audio.m4a",
            AudioFormat::Ogg => "audio.ogg",
            AudioFormat::Webm => "audio.webm",
        }
    }

    /// The extension a kept file gets, without the dot
    pub fn extension(self) -> &'static str {
        match self {
            AudioFormat::Wav => "wav",
            AudioFormat::Flac => "flac",
            AudioFormat::Mp3 => "mp3",
            AudioFormat::M4a => "m4a",
            AudioFormat::Ogg => "ogg",
            AudioFormat::Webm => "webm",
        }
    }
}

/// The format of an uploaded file, by its extension; `None` for a file the
/// engines can't take.
pub fn format_for_file(name: &str) -> Option<AudioFormat> {
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match extension.as_str() {
        "wav" => Some(AudioFormat::Wav),
        "flac" => Some(AudioFormat::Flac),
        "mp3" | "mpeg" | "mpga" => Some(AudioFormat::Mp3),
        "m4a" | "mp4" => Some(AudioFormat::M4a),
        "ogg" | "oga" | "opus" => Some(AudioFormat::Ogg),
        "webm" => Some(AudioFormat::Webm),
        _ => None,
    }
}

/// A recording as a file in memory, ready to upload.
pub struct EncodedAudio {
    pub bytes: Vec<u8>,
    pub format: AudioFormat,
}

impl EncodedAudio {
    pub fn size_kb(&self) -> usize {
        self.bytes.len() / 1024
    }
}

/// Packs 16 kHz mono samples as `format`. FLAC falls back to WAV if the
/// encoder fails, so a dictation never fails for that.
pub fn encode(samples: &[f32], format: AudioFormat) -> Result<EncodedAudio, String> {
    let started = std::time::Instant::now();
    let encoded = match format {
        AudioFormat::Flac => match encode_flac(samples) {
            Ok(bytes) => EncodedAudio { bytes, format },
            Err(e) => {
                log::warn!("FLAC encoding failed, sending WAV instead: {}", e);
                EncodedAudio { bytes: encode_wav(samples)?, format: AudioFormat::Wav }
            }
        },
        AudioFormat::Wav => EncodedAudio { bytes: encode_wav(samples)?, format },
        // Only WAV and FLAC are ever packed; an uploaded file keeps its own bytes
        _ => EncodedAudio { bytes: encode_wav(samples)?, format: AudioFormat::Wav },
    };
    log::debug!(
        "Audio packed as {:?}: {} KB in {} ms",
        encoded.format,
        encoded.size_kb(),
        started.elapsed().as_millis()
    );
    Ok(encoded)
}

fn to_pcm16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
}

/// 16 kHz mono 16-bit PCM WAV.
pub fn encode_wav(samples: &[f32]) -> Result<Vec<u8>, String> {
    let spec = WavSpec { channels: 1, sample_rate: TARGET_SAMPLE_RATE, bits_per_sample: 16, sample_format: SampleFormat::Int };
    let mut buffer = Cursor::new(Vec::with_capacity(44 + samples.len() * 2));
    let mut writer = WavWriter::new(&mut buffer, spec)
        .map_err(|e| format!("Failed to start the WAV data: {}", e))?;
    for &sample in samples {
        writer
            .write_sample(to_pcm16(sample))
            .map_err(|e| format!("Failed to write WAV data: {}", e))?;
    }
    writer
        .finalize()
        .map_err(|e| format!("Failed to finish the WAV data: {}", e))?;
    Ok(buffer.into_inner())
}

/// 16 kHz mono 16-bit FLAC.
pub fn encode_flac(samples: &[f32]) -> Result<Vec<u8>, String> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;

    let pcm: Vec<i32> = samples.iter().map(|&s| to_pcm16(s) as i32).collect();
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, e)| format!("Invalid FLAC settings: {:?}", e))?;
    let source = flacenc::source::MemSource::from_samples(&pcm, 1, 16, TARGET_SAMPLE_RATE as usize);
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| format!("FLAC encoding failed: {:?}", e))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| format!("FLAC writing failed: {:?}", e))?;
    Ok(sink.into_inner())
}

fn decode_wav_raw(bytes: &[u8]) -> Result<DecodedAudio, String> {
    let mut reader = hound::WavReader::new(Cursor::new(bytes))
        .map_err(|e| format!("The file isn't a WAV file Typr can read: {}", e))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1);
    let sample_rate = spec.sample_rate.max(1);
    let samples = match spec.sample_format {
        SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<Vec<f32>, _>>()
            .map_err(|e| format!("Failed to read the WAV samples: {}", e))?,
        SampleFormat::Int => {
            // 8-bit WAV is unsigned, but hound hands it out signed
            let scale = (1i64 << spec.bits_per_sample.saturating_sub(1).min(31)) as f32;
            reader
                .samples::<i32>()
                .map(|sample| sample.map(|value| value as f32 / scale))
                .collect::<Result<Vec<f32>, _>>()
                .map_err(|e| format!("Failed to read the WAV samples: {}", e))?
        }
    };
    Ok(DecodedAudio { samples, sample_rate, channels })
}

fn decode_with_symphonia(hint_ext: Option<&str>, bytes: &[u8]) -> Result<DecodedAudio, String> {
    let mut hint = Hint::new();
    if let Some(ext) = hint_ext.map(|e| e.trim().trim_start_matches('.')).filter(|e| !e.is_empty()) {
        hint.with_extension(ext);
    }
    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("Unsupported or invalid audio format: {}", e))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "No readable audio track found in the file".to_string())?;
    let track_id = track.id;
    let mut sample_rate = track.codec_params.sample_rate.unwrap_or(0);
    let mut channels = track.codec_params.channels.map(|c| c.count() as u16).unwrap_or(0);

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("Unsupported audio codec: {}", e))?;

    let mut out = Vec::new();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(e) => return Err(format!("Failed while reading audio packets: {}", e)),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                if sample_rate == 0 {
                    sample_rate = spec.rate;
                }
                if channels == 0 {
                    channels = spec.channels.count() as u16;
                }
                let buf = sample_buf.get_or_insert_with(|| {
                    SampleBuffer::<f32>::new(decoded.capacity().max(decoded.frames()) as u64, spec)
                });
                let needed_samples = decoded.frames().saturating_mul(spec.channels.count());
                if buf.capacity() < needed_samples {
                    *buf = SampleBuffer::<f32>::new(
                        decoded.frames().max(decoded.capacity()) as u64,
                        spec,
                    );
                }
                buf.copy_interleaved_ref(decoded);
                out.extend_from_slice(buf.samples());
            }
            Err(SymphoniaError::DecodeError(msg)) => {
                log::debug!("Skipping malformed audio frame: {}", msg);
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
            }
            Err(e) => return Err(format!("Failed to decode audio: {}", e)),
        }
    }

    if out.is_empty() {
        return Err("The audio file contained no playable samples".to_string());
    }
    Ok(DecodedAudio {
        samples: out,
        sample_rate: sample_rate.max(1),
        channels: channels.max(1),
    })
}

/// Decodes WAV, FLAC, MP3, M4A/AAC, or Ogg Vorbis bytes into interleaved float
/// samples at their native sample rate and channel count.
pub fn decode_audio(hint_ext: Option<&str>, bytes: &[u8]) -> Result<DecodedAudio, String> {
    let is_wav = hint_ext.is_some_and(|e| e.trim().trim_start_matches('.').eq_ignore_ascii_case("wav"))
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE");
    if is_wav {
        if let Ok(decoded) = decode_wav_raw(bytes) {
            return Ok(decoded);
        }
    }
    decode_with_symphonia(hint_ext, bytes)
}

/// Converts any supported audio file bytes (`name` gives its extension hint)
/// into 16 kHz mono 16-bit PCM WAV bytes for local or Polza transcription.
pub fn convert_to_wav_16k(name: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let ext = name.rsplit_once('.').map(|(_, ext)| ext);
    let decoded = decode_audio(ext, bytes)?;
    let mono = mix_to_mono(decoded.samples, decoded.channels);
    let resampled = resample(&mono, decoded.sample_rate, TARGET_SAMPLE_RATE);
    if resampled.is_empty() {
        return Err("The file holds no audio".to_string());
    }
    encode_wav(&resampled)
}

/// The samples of a WAV file, mono at 16 kHz like a recording: any rate,
/// 8–32-bit PCM or float.
pub fn decode_wav(bytes: &[u8]) -> Result<Vec<f32>, String> {
    let decoded = decode_wav_raw(bytes)?;
    let mono = mix_to_mono(decoded.samples, decoded.channels);
    log::info!(
        "WAV file: {} Hz, {} channel(s), {:.1} s",
        decoded.sample_rate,
        decoded.channels,
        mono.len() as f32 / decoded.sample_rate as f32
    );
    Ok(resample(&mono, decoded.sample_rate, TARGET_SAMPLE_RATE))
}

fn to_dbfs(amplitude: f32) -> f32 {
    if amplitude <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * amplitude.log10()
    }
}

/// Converts `input` from `from` Hz to `to` Hz, each output sample a straight
/// line between the two input samples around it. Plain, but enough for
/// speech going to a recognizer.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == 0 || to == 0 || from == to || input.is_empty() {
        return input.to_vec();
    }
    let step = f64::from(from) / f64::from(to);
    let last = input.len() - 1;
    let len = (input.len() as f64 / step) as usize;
    (0..len)
        .map(|n| {
            let position = n as f64 * step;
            let left = (position as usize).min(last);
            let right = (left + 1).min(last);
            let (a, b) = (f64::from(input[left]), f64::from(input[right]));
            (a + (b - a) * (position - left as f64)) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_the_level_and_scales_the_length() {
        let steady = vec![0.25f32; 44100];
        let converted = resample(&steady, 44100, TARGET_SAMPLE_RATE);
        assert_eq!(converted.len(), 16000);
        assert!(converted.iter().all(|&s| (s - 0.25).abs() < 1e-6));
        assert!(resample(&[], 48000, TARGET_SAMPLE_RATE).is_empty());
    }

    #[test]
    fn resampling_draws_lines_between_samples() {
        assert_eq!(resample(&[0.0, 1.0], 1, 2), vec![0.0, 0.5, 1.0, 1.0]);
        assert_eq!(resample(&[0.0, 0.5, 1.0, 0.5], 2, 1), vec![0.0, 1.0]);
    }

    #[test]
    fn stereo_is_averaged_to_mono() {
        assert_eq!(mix_to_mono(vec![1.0, 0.0, 0.5, 0.5], 2), vec![0.5, 0.5]);
        assert_eq!(mix_to_mono(vec![0.3, 0.6], 1), vec![0.3, 0.6]);
    }

    /// A second of a 440 Hz tone with a little noise, like speech it is not
    /// silent and compresses well
    fn tone() -> Vec<f32> {
        (0..TARGET_SAMPLE_RATE)
            .map(|i| {
                let t = i as f32 / TARGET_SAMPLE_RATE as f32;
                0.3 * (t * 440.0 * std::f32::consts::TAU).sin() + 0.01 * ((i * 7919 % 101) as f32 / 101.0 - 0.5)
            })
            .collect()
    }

    #[test]
    fn test_wav_in_memory() {
        let samples = tone();
        let wav = encode_wav(&samples).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        let reader = hound::WavReader::new(Cursor::new(wav)).unwrap();
        assert_eq!(reader.spec().sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(reader.len() as usize, samples.len());
    }

    #[test]
    fn test_flac_is_smaller_than_wav() {
        let samples = tone();
        let flac = encode(&samples, AudioFormat::Flac).unwrap();
        assert_eq!(flac.format, AudioFormat::Flac);
        assert_eq!(&flac.bytes[..4], b"fLaC");
        assert!(flac.bytes.len() < encode_wav(&samples).unwrap().len() * 3 / 4);
        assert_eq!(flac.format.mime(), "audio/flac");
    }

    #[test]
    fn test_wav_files_are_read_back_as_samples() {
        let samples = tone();
        let wav = encode_wav(&samples).unwrap();
        let decoded = decode_wav(&wav).unwrap();
        assert_eq!(decoded.len(), samples.len());
        // 16-bit PCM: within one step of the original
        assert!(decoded.iter().zip(&samples).all(|(a, b)| (a - b).abs() < 2.0 / 32767.0));
        assert!(decode_wav(b"not a wav file").is_err());
    }

    #[test]
    fn test_uploaded_file_formats() {
        assert_eq!(format_for_file("note.WAV"), Some(AudioFormat::Wav));
        assert_eq!(format_for_file("voice.mp3"), Some(AudioFormat::Mp3));
        assert_eq!(format_for_file("clip.m4a"), Some(AudioFormat::M4a));
        assert_eq!(format_for_file("memo.ogg"), Some(AudioFormat::Ogg));
        assert_eq!(format_for_file("voice.OPUS"), Some(AudioFormat::Ogg));
        assert_eq!(format_for_file("meeting.webm"), Some(AudioFormat::Webm));
        assert_eq!(format_for_file("notes.txt"), None);
        assert_eq!(format_for_file("no-extension"), None);
        assert_eq!(AudioFormat::Mp3.file_name(), "audio.mp3");
        assert_eq!(AudioFormat::Ogg.file_name(), "audio.ogg");
        assert_eq!(AudioFormat::Ogg.mime(), "audio/ogg");
        assert_eq!(AudioFormat::M4a.mime(), "audio/mp4");
    }

    #[test]
    fn test_flac_decodes_and_converts_to_wav_16k() {
        // Use an exact multiple of flacenc's 4096-sample block size so STREAMINFO
        // has min == max block size matching Symphonia's fixed-block check.
        let mut samples = tone();
        samples.resize(4096 * 4, 0.0);
        let flac = encode(&samples, AudioFormat::Flac).unwrap();
        let decoded = decode_audio(Some("flac"), &flac.bytes).unwrap();
        assert_eq!(decoded.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.samples.len(), samples.len());

        let wav = convert_to_wav_16k("clip.flac", &flac.bytes).unwrap();
        assert_eq!(&wav[..4], b"RIFF");

        // Verify Symphonia's own pipeline also decodes standard PCM WAV directly.
        let symph_wav = decode_with_symphonia(Some("wav"), &wav).unwrap();
        assert_eq!(symph_wav.sample_rate, TARGET_SAMPLE_RATE);
        assert_eq!(symph_wav.samples.len(), samples.len());

        assert!(decode_audio(None, b"garbage").is_err());
    }

    #[test]
    fn test_to_dbfs() {
        assert_eq!(to_dbfs(1.0), 0.0);
        assert!(to_dbfs(0.0).is_infinite());
    }

    #[test]
    fn test_streaming_resampler_matches_batch() {
        let mut interleaved = Vec::new();
        for i in 0..4800 {
            let t = i as f32 / 48_000.0;
            let left = (t * 440.0 * std::f32::consts::TAU).sin() * 0.4;
            let right = (t * 220.0 * std::f32::consts::TAU).sin() * 0.2;
            interleaved.push(left);
            interleaved.push(right);
        }
        let mut rs = StreamingResampler::new(48_000, TARGET_SAMPLE_RATE, 2);
        let mut streamed = Vec::new();
        for chunk in interleaved.chunks(333) {
            streamed.extend(rs.push(chunk));
        }
        let mono = mix_to_mono(interleaved, 2);
        let batch = resample(&mono, 48_000, TARGET_SAMPLE_RATE);
        assert!((streamed.len() as isize - batch.len() as isize).abs() <= 1);
        let common = streamed.len().min(batch.len());
        assert!(common > 1500);
        for i in 0..common {
            assert!((streamed[i] - batch[i]).abs() < 1e-4, "mismatch at {i}: {} vs {}", streamed[i], batch[i]);
        }

        let mut direct = StreamingResampler::new(TARGET_SAMPLE_RATE, TARGET_SAMPLE_RATE, 1);
        assert_eq!(direct.push(&[0.1, 0.2, 0.3]), vec![0.1, 0.2, 0.3]);
    }
}
