//! Embedded TinyASR inference wrapper (vendored pure-Rust `tinyasr` crate).
//!
//! Runs purely on CPU with SIMD acceleration (AVX/AVX2/AVX-512 on x86_64)
//! and streams `.tzf` files directly from disk via `Models::load_file`.

use std::path::Path;

use super::tiny_catalog::TinyPackSpec;

/// One loaded TinyASR language pack in memory.
pub struct LoadedTiny {
    pub spec: &'static TinyPackSpec,
    pub models: tinyasr::Models,
    pub has_para: bool,
}

impl LoadedTiny {
    pub fn load(
        spec: &'static TinyPackSpec,
        pack_path: &Path,
        vad_path: &Path,
        para_path: Option<&Path>,
    ) -> Result<Self, String> {
        let mut models = tinyasr::Models::load_file(pack_path, vad_path)
            .map_err(|e| format!("Failed to load TinyASR pack '{}': {}", spec.id, e))?;
        let threads = default_threads();
        models.set_threads(threads);
        let has_para = if let Some(path) = para_path.filter(|p| p.is_file()) {
            match models.set_para_file(Some(path)) {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("TinyASR tinypar disabled ({}): {}", path.display(), e);
                    false
                }
            }
        } else {
            false
        };
        log::info!(
            "TinyASR pack '{}' loaded (langs: {}, threads: {}, tinypar: {})",
            spec.id,
            models.langs().join(", "),
            threads,
            has_para
        );
        Ok(Self {
            spec,
            models,
            has_para,
        })
    }

    pub fn transcribe(&self, lang: &str, samples: &[f32]) -> Result<String, String> {
        let mut tx = tinyasr::Transcription::new(&self.models, lang, tinyasr::DEFAULT_BEAM)?;
        tx.push(samples);
        tx.finish();
        let mut words = Vec::new();
        for chunk in tx {
            words.extend(chunk);
        }
        Ok(join_words(&words))
    }
}

/// Loads `tinylid` (78-language spoken LID) with Silero VAD attached.
pub fn load_lid(lid_path: &Path, vad_path: &Path) -> Result<tinyasr::lid::Model, String> {
    let mut lid = tinyasr::lid::Model::from_file(lid_path)
        .map_err(|e| format!("Failed to load tinylid: {}", e))?;
    let vad_bytes = std::fs::read(vad_path)
        .map_err(|e| format!("Failed to read Silero VAD {}: {}", vad_path.display(), e))?;
    lid.set_vad(&vad_bytes)
        .map_err(|e| format!("Failed to attach Silero VAD to tinylid: {}", e))?;
    lid.set_threads(default_threads());
    Ok(lid)
}

/// Picks a `(pack, language_code)` using `tinylid` across the supplied
/// installed packs. Returns `None` if speech cannot be identified.
pub fn detect_pack_and_lang(
    lid: &tinyasr::lid::Model,
    samples: &[f32],
    installed: &[&'static TinyPackSpec],
) -> Option<(&'static TinyPackSpec, String)> {
    let mut candidates: Vec<&str> = Vec::new();
    for spec in installed {
        for &code in spec.codes {
            if !candidates.contains(&code) {
                candidates.push(code);
            }
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let (detected, prob) = lid.detect(samples, &candidates)?;
    let chosen = installed.iter().copied().find(|spec| spec.contains_code(&detected))?;
    log::info!(
        "tinylid detected '{}' (p={:.2}) -> pack '{}'",
        detected,
        prob,
        chosen.id
    );
    Some((chosen, detected))
}

/// Picks the language code inside an already-loaded pack:
/// 1. Explicit `language_hint` if the pack supports it.
/// 2. The only language if the pack has one.
/// 3. `tinylid` among `models.langs()` if available.
/// 4. First language advertised by the model file.
pub fn choose_lang_in_pack(
    loaded: &LoadedTiny,
    lid: Option<&tinyasr::lid::Model>,
    language_hint: Option<&str>,
    samples: &[f32],
) -> String {
    let langs = loaded.models.langs();
    if let Some(hint) = language_hint {
        let h = hint.trim().to_ascii_lowercase();
        let h_base = h.split(['-', '_']).next().unwrap_or(&h);
        if let Some(found) = langs.iter().copied().find(|code| {
            let c = code.to_ascii_lowercase();
            let c_base = c.split(['-', '_']).next().unwrap_or(&c);
            c == h || c_base == h_base
        }) {
            return found.to_string();
        }
    }
    if langs.len() == 1 {
        return langs[0].to_string();
    }
    if let Some(lid) = lid {
        if let Some((detected, prob)) = lid.detect(samples, &langs) {
            log::info!(
                "tinylid picked '{}' (p={:.2}) inside pack '{}'",
                detected,
                prob,
                loaded.spec.id
            );
            return detected;
        }
    }
    langs
        .first()
        .copied()
        .or_else(|| loaded.spec.codes.first().copied())
        .unwrap_or("en")
        .to_string()
}

/// Tracks committed and provisional words emitted by `tinyasr::Session` and
/// formats the live text shown while speaking and the final text on stop.
#[derive(Default)]
pub struct RealtimeTracker {
    committed: Vec<tinyasr::Word>,
    open: Vec<tinyasr::Word>,
    tail: Vec<tinyasr::Word>,
}

impl RealtimeTracker {
    pub fn apply_events(&mut self, events: Vec<tinyasr::Event>) {
        for event in events {
            match event {
                tinyasr::Event::Commit(words) => self.committed.extend(words),
                tinyasr::Event::Replace(words) => {
                    self.committed = words;
                    self.open.clear();
                    self.tail.clear();
                }
                tinyasr::Event::Partial { open, tail } => {
                    self.open = open;
                    self.tail = tail;
                }
                tinyasr::Event::Eou { .. } => {}
            }
        }
    }

    /// Single-line text suitable for live insertion during speech.
    /// Collapses newlines to spaces and suppresses the provisional trailing
    /// `"..."` marker added by `tinyasr::Session` during mid-sentence pauses.
    pub fn live_text(&self) -> String {
        let has_partial = !self.open.is_empty() || !self.tail.is_empty();
        let mut all = Vec::with_capacity(self.committed.len() + self.open.len() + self.tail.len());
        all.extend_from_slice(&self.committed);
        all.extend_from_slice(&self.open);
        all.extend_from_slice(&self.tail);
        if has_partial {
            if let Some(last) = all.last_mut() {
                if let Some(stripped) = last.text.strip_suffix("...") {
                    if !stripped.is_empty() {
                        last.text = stripped.to_string();
                    }
                }
            }
        }
        let joined = join_words(&all);
        if !joined.contains(['\r', '\n']) {
            return joined;
        }
        joined
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Final transcript after `Session::finish()` (preserves `tinypar` newlines).
    pub fn final_text(&self) -> String {
        if self.open.is_empty() && self.tail.is_empty() {
            return join_words(&self.committed);
        }
        let mut all = Vec::with_capacity(self.committed.len() + self.open.len() + self.tail.len());
        all.extend_from_slice(&self.committed);
        all.extend_from_slice(&self.open);
        all.extend_from_slice(&self.tail);
        join_words(&all)
    }
}

/// Joins decoded TinyASR words respecting `word.join` and newline tokens.
pub fn join_words(words: &[tinyasr::Word]) -> String {
    let mut out = String::new();
    for word in words {
        let text = word.text.as_str();
        if text.is_empty() {
            continue;
        }
        if text.chars().all(|c| c == '\n' || c == '\r') {
            while out.ends_with(' ') {
                out.pop();
            }
            out.push_str(text);
            continue;
        }
        if !out.is_empty() && !word.join && !out.ends_with(['\n', '\r', ' ']) {
            out.push(' ');
        }
        out.push_str(text);
    }
    out.trim().to_string()
}

fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(2)
}

#[cfg(test)]
mod tests {
    use super::join_words;
    use tinyasr::Word;

    fn w(text: &str, join: bool) -> Word {
        Word {
            text: text.to_string(),
            start: 0.0,
            end: 0.0,
            join,
        }
    }

    #[test]
    fn test_join_words_handles_spaces_join_and_newlines() {
        assert_eq!(join_words(&[w("Hello", false), w("world.", false)]), "Hello world.");
        assert_eq!(join_words(&[w("你", false), w("好", true), w("。", true)]), "你好。");
        assert_eq!(
            join_words(&[w("First.", false), w("\n\n", true), w("Second.", false)]),
            "First.\n\nSecond."
        );
        assert_eq!(join_words(&[]), "");
    }

    #[test]
    fn test_realtime_tracker_commit_partial_and_replace() {
        let mut tracker = super::RealtimeTracker::default();
        tracker.apply_events(vec![tinyasr::Event::Partial {
            open: vec![w("Hello", false)],
            tail: vec![w("world...", false)],
        }]);
        assert_eq!(tracker.live_text(), "Hello world");

        tracker.apply_events(vec![
            tinyasr::Event::Commit(vec![w("Hello", false), w("world.", false)]),
            tinyasr::Event::Partial { open: vec![], tail: vec![] },
        ]);
        assert_eq!(tracker.live_text(), "Hello world.");
        assert_eq!(tracker.final_text(), "Hello world.");

        tracker.apply_events(vec![tinyasr::Event::Replace(vec![
            w("Hello", false),
            w("world.", false),
            w("\n\n", true),
            w("Next.", false),
        ])]);
        assert_eq!(tracker.live_text(), "Hello world. Next.");
        assert_eq!(tracker.final_text(), "Hello world.\n\nNext.");
    }
}
