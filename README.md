<h3 align="left"><img src="assets/logo.svg" width="48" height="48" alt="Typr logo" align="absmiddle" /> Typr</h3>

<p align="left">
  <a href="https://github.com/neodym121/typr/releases/latest"><img src="https://img.shields.io/github/v/release/neodym121/typr?logo=github" alt="release" /></a>
  <a href="https://tauri.app/"><img src="https://img.shields.io/badge/tauri-2-blue?logo=tauri" alt="tauri" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/slint-1.18-blue?logo=slint" alt="slint" /></a>
  <a href="https://github.com/neodym121/typr/blob/main/LICENSE"><img src="https://img.shields.io/github/license/neodym121/typr" alt="license" /></a>
</p>

<p align="left">
  <b>English</b> · <a href="README.ru.md">Русский</a>
</p>

Typr is a lightweight desktop dictation app for Windows.

## Features

### Dictation & Text

- **Global hotkey:** a key combination, one modifier key alone (like Alt) or a single mouse button (middle or side).
- **Fullscreen apps:** the hotkeys can be ignored while a window covers a whole screen, so games and videos don't trigger a dictation.
- **Local recognition** with [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp): Parakeet Ultra, Whisper Large v3, Large v3 Turbo and Qwen3 ASR 0.6B run on your computer, the audio never leaves it. They run on the GPU through Vulkan or on the CPU.
- **Cloud speech-to-text providers:** Groq, AssemblyAI and Polza.AI
- **Post-processing:** an AI model polishes the text before it is pasted, in different styles.
- **History:** the latest dictations by day, with audio playback and both the original and post-processed text.

### AI assistant

- **Quick Ask:** select text in any app, press the dictation hotkey and ask about it out loud.
- **Select&Edit:** select text, hold its hotkey and say what to do with it, "translate this into Russian".
- **Web search:** with an [Exa](https://exa.ai/) key, the model searches the web when a question needs fresh facts.

### App

- **Tiny footprint:** up to 15 MB of RAM! The settings window's WebView is released when it's closed, and the recording indicator and the Quick Ask window are drawn natively.
- **Developer mode:** a live log of everything the app does, for troubleshooting.
- **English and Russian interface**, dark and minimal.

## Building

GitHub Actions (`.github/workflows/build.yml`) builds one zip with the `.msi` installer and the portable `.exe` when a `v*` tag is pushed or the workflow is started manually:

```bash
git tag v3.8.0
git push origin v3.8.0
```

Local development needs [Rust](https://rustup.rs/) and [Node.js](https://nodejs.org/) 20+:

```bash
npm install
npm run tauri dev
```

## Screenshot

<p align="left">
  <img src="assets/screenshot-en.png" width="720" alt="Typr settings window" />
</p>

## Credits

- Original project by [albertshiney](https://github.com/albertshiney/typr)
- Quick Ask window: [Slint](https://slint.dev/) (Royalty-free license 2.0)
- Icons: [Lucide](https://lucide.dev/) (ISC); flags: [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0)
- AI tools were used in the development of this software

## License

[MIT](LICENSE)
