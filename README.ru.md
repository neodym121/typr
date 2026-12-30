<h3 align="left"><img src="assets/logo.svg" width="48" height="48" alt="Логотип Typr" align="absmiddle" /> Typr</h3>

<p align="left">
  <a href="https://github.com/neodym121/typr/releases/latest"><img src="https://img.shields.io/github/v/release/neodym121/typr?logo=github" alt="release" /></a>
  <a href="https://slint.dev/"><img src="https://img.shields.io/badge/slint-1.19-blue?logo=slint" alt="slint" /></a>
  <a href="https://github.com/neodym121/typr/blob/main/LICENSE"><img src="https://img.shields.io/github/license/neodym121/typr" alt="license" /></a>
</p>

<p align="left">
  <a href="README.md">English</a> · <b>Русский</b>
</p>

Typr - лёгкое приложение для голосового набора текста на Windows.

## Возможности

### Диктовка & текст

- **Глобальный хоткей:** сочетание клавиш, один модификатор (например, Alt) или одна кнопка мыши (средняя или боковая).
- **Локальное распознавание** через [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp) (Parakeet Ultra, Whisper Large v3, Large v3 Turbo, Qwen3 ASR 0.6B на видеокарте через Vulkan или на процессоре) и [TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) (38 компактных языковых пакетов на CPU с выборочной загрузкой и опциональным автоопределением языка). Звук никуда не уходит.
- **Облачные провайдеры распознавания:** Groq, AssemblyAI и Polza.AI
- **Постобработка:** нейросеть дорабатывает текст перед вставкой, в разных стилях.
- **История:** последние диктовки по дням, с аудиозаписью и обоими вариантами текста.

### AI-ассистент

- **Quick Ask:** выделите текст в любом приложении, нажмите хоткей диктовки и спросите о нём вслух.
- **Select&Edit:** выделите текст, зажмите хоткей и скажите, что с ним сделать, например «переведи это на русский».
- **Поиск в интернете:** с ключом [Exa](https://exa.ai/) модель ищет свежие факты в сети, когда они нужны для ответа.

### Приложение

- **Крошечный размер:** до 15 МБ ОЗУ! Весь интерфейс рисуется нативно на [Slint](https://slint.dev/), без WebView.
- **Режим разработчика:** живой лог всего, что делает приложение, для отладки.
- **Интерфейс на английском и русском**, тёмный и минималистичный.

## Сборка

GitHub Actions (`.github/workflows/build.yml`) собирает релиз и прикрепляет к GitHub Release два файла при пуше тега `v*`: установщик `.msi` (`Typr_<version>_x64.msi`) и портативный `.exe` (`Typr_<version>_x64_portable.exe`). Ручной запуск workflow загружает те же два файла как артефакт сборки.

```bash
git tag v4.2.0
git push origin v4.2.0
```

Для локальной разработки нужен только Rust:

```bash
cd src-tauri
cargo run
```

## Скриншот

<p align="left">
  <img src="assets/screenshot-ru.png" width="720" alt="Окно параметров Typr" />
</p>

## Благодарности

- Оригинальный проект - [albertshiney](https://github.com/albertshiney/typr)
- Интерфейс: [Slint](https://slint.dev/) (лицензия Royalty-free 2.0)
- Компактные CPU-пакеты: [TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) / `tinyasr` (Apache 2.0)
- Иконки: [Lucide](https://lucide.dev/) (ISC); флаги: [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0)
- Звуки: [hex](https://github.com/anomalyco/hex) от [anomalyco](https://github.com/anomalyco/)
- AI-инструменты использовались при разработке этого ПО

## Лицензия

[MIT](LICENSE)
