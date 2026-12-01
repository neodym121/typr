<h3 align="left"><img src="assets/logo.svg" width="48" height="48" alt="Логотип Typr" align="absmiddle" /> Typr</h3>

<p align="left">
  <a href="https://github.com/neodym121/typr/releases/latest"><img src="https://img.shields.io/github/v/release/neodym121/typr?logo=github" alt="release" /></a>
  <a href="https://tauri.app/"><img src="https://img.shields.io/badge/tauri-2-blue?logo=tauri" alt="tauri" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/slint-1.18-blue?logo=slint" alt="slint" /></a>
  <a href="https://github.com/neodym121/typr/blob/main/LICENSE"><img src="https://img.shields.io/github/license/neodym121/typr" alt="license" /></a>
</p>

<p align="left">
  <a href="README.md">English</a> · <b>Русский</b>
</p>

Typr — лёгкое приложение для голосового ввода на Windows.

## Возможности

### Диктовка & Текст

- **Глобальный хоткей:** сочетание клавиш, один модификатор (например, Alt) или одна кнопка мыши (средняя или боковая).
- **Полноэкранные приложения:** хоткеи можно отключить, пока какое-то окно занимает весь экран, чтобы игры и видео не запускали диктовку.
- **Локальное распознавание** через [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp): Parakeet Ultra, Whisper Large v3, Large v3 Turbo и Qwen3 ASR 0.6B работают прямо на компьютере, звук никуда не уходит. Работают на видеокарте через Vulkan или на процессоре.
- **Облачные провайдеры распознавания:** Groq, AssemblyAI и Polza.AI
- **Постобработка:** нейросеть дорабатывает текст перед вставкой в разных стилях.
- **История:** последние диктовки по дням, с прослушиванием записи и обеими версиями текста.

### ИИ-помощник

- **Quick Ask:** выделите текст в любом приложении, нажмите хоткей диктовки и спросите о нём вслух.
- **Select&Edit:** выделите текст, зажмите его хоткей и скажите, что с ним сделать, например «переведи это на английский».
- **Поиск в интернете:** с ключом [Exa](https://exa.ai/) модель ищет в сети, когда вопросу нужны свежие факты.

### Приложение

- **Минимум памяти:** до 15 МБ ОЗУ! WebView окна настроек выгружается после закрытия, а индикатор записи и окно Quick Ask рисуются нативно.
- **Режим разработчика:** живой лог всего, что делает приложение, для поиска проблем.
- **Интерфейс на русском и английском**, тёмный и минималистичный.

## Сборка

GitHub Actions (`.github/workflows/build.yml`) собирает один zip с установщиком `.msi` и портативным `.exe` при пуше тега вида `v*` или при ручном запуске workflow:

```bash
git tag v3.8.0
git push origin v3.8.0
```

Для локальной разработки нужны [Rust](https://rustup.rs/) и [Node.js](https://nodejs.org/) 20+:

```bash
npm install
npm run tauri dev
```

## Скриншот

<p align="left">
  <img src="assets/screenshot-ru.png" width="720" alt="Окно настроек Typr" />
</p>

## Авторы

- Оригинальный проект — [albertshiney](https://github.com/albertshiney/typr)
- Окно Quick Ask: [Slint](https://slint.dev/) (лицензия Royalty-free 2.0)
- Иконки: [Lucide](https://lucide.dev/) (ISC); флаги: [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0)
- ИИ-инструменты использовались при разработке этого ПО

## Лицензия

[MIT](LICENSE)
