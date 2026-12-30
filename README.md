<div align="center">

# 🎬 35mm Club

**Your cinema. Your rules.** · **Твоя кинотека. Твои правила.** · **你的影院。你的规则。**

A local-first movie, TV & anime tracker with XP, ranks, achievements, a ribbon rack, a redesigned roulette — and direct Wi-Fi sync between your own devices.

[![Version](https://img.shields.io/badge/version-1.4.0-ff9000?style=flat-square)](https://github.com/invisiblelevel/35mm-club/releases/latest)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Android%20%7C%20Linux%20%7C%20macOS-2b2b2b?style=flat-square)](#-install)
[![Tauri](https://img.shields.io/badge/Tauri-2.12-24C8DB?style=flat-square&logo=tauri&logoColor=white)](https://tauri.app)
[![Svelte](https://img.shields.io/badge/Svelte-5-FF3E00?style=flat-square&logo=svelte&logoColor=white)](https://svelte.dev)
[![License](https://img.shields.io/badge/license-MIT-3da639?style=flat-square)](LICENSE)
[![GitHub stars](https://img.shields.io/github/stars/invisiblelevel/35mm-club?style=flat-square&color=ff9000&logo=github&logoColor=white)](https://github.com/invisiblelevel/35mm-club/stargazers)

[**⬇ Download latest**](https://github.com/invisiblelevel/35mm-club/releases/latest) · [**🌐 Website**](https://invisiblelevel.github.io/35mm-club/) · [**🗂 Releases**](https://github.com/invisiblelevel/35mm-club/releases) · [**🐛 Issues**](https://github.com/invisiblelevel/35mm-club/issues)

<a href="https://invisiblelevel.github.io/35mm-club/">
  <img src="docs/screenshot.png" alt="35mm Club — library screenshot" width="880" />
</a>

**English** · [Русский](#русский) · [中文](#中文)

</div>

---

## Why 35mm Club

**35mm Club is the watch tracker for people who take movie night seriously — minus the cloud.**

Add a film, mark episodes, rate it, write a line in your diary. The app quietly turns that history into XP, ten military-style ranks and 300+ achievements. Everything lives on your device, and the whole interface speaks English, Russian and Simplified Chinese.

No account. No subscription. No telemetry. Windows, Android, Linux and macOS — pick your screen and press play.

| 🎞️ 3 | 🏆 300+ | 🎖️ 10 | ☁️ 0 |
| :--: | :--: | :--: | :--: |
| libraries in one | achievements | ranks to earn | clouds involved |

## 🚀 What's new in 1.4.0

| | |
| :-- | :-- |
| 💾 **Backup v2** | A versioned JSON backup with all of your data, restored in a single transaction — all or nothing. Old v1 backups still import; anything v1 never saved (TV progress, notes) can't be recovered from them. |
| 📒 **XP ledger** | XP is now backed by a ledger, so repeated actions are idempotent: the same episode or status action can't award XP twice. Toggling a status or unmarking an episode no longer farms XP. |
| 🔐 **Sync hardening** | Incoming changes are validated, every sync message is signed for the session, deletions leave tombstones, and a new device needs explicit approval on **both** devices. |
| 🔗 **Anime links** | Fixed corrupted anime links. |
| 👯 **Duplicate titles** | Duplicate-title glitches are fixed. |
| 🌍 **i18n polish** | Copy and translation fixes across English, Russian and Chinese. |
| 🎡 **Roulette redesign** | A fresh look for "What to watch?" — spin the wheel, get a winner, add it to your library in one click. |
| ⭐ **Star prompt** | The support modal now invites you to star 35mm Club on GitHub. |
| 💻 **More platforms** | macOS (universal) and Linux (AppImage, .deb, .rpm) join Windows and Android. |

## ✨ Highlights

### 🎞️ Your library, three ways

- **Movies, TV shows and anime** in one place, with metadata from TMDB, Shikimori, AniList and Bangumi.
- **Episode-level tracking** — seasons, episodes and watch progress, with automatic completion detection for anime.
- **Half-star ratings** from 0.5 to 10.0, and statuses from planned to completed.
- **Rewatches and diary** — log every watch with a date, rating and notes; a dedicated Rewatches view counts them all.
- **Custom collections** — your own lists with poster previews.
- **Statistics** — status, rating, month and weekday donuts, plus top-rated and most-rewatched lists.

### 🎖️ A little military flair

- **300+ achievements** across Common, Rare, Epic and Legendary tiers, each with its own icon and description.
- **10 ranks**, from Private to General, earned with XP.
- **Ribbon rack (kokarda)** — unlocks at level 20 (Major) and grows as you climb and collect.
- **Roulette** — let the wheel pick tonight's watch from a random pool of movies, shows or anime; add the winner in one click.

### 🔒 Private by design

- **Local-first.** Your library lives in a SQLite database on your device. No account, no cloud, no telemetry, no analytics.
- **Offline-friendly.** Your data and cached metadata stay usable without internet; fetching new titles and posters needs a connection.
- **Wi-Fi sync between your devices** — direct device-to-device sync on the same local network. Pair once (both devices confirm the first connection), then sync with one button. No relay, no cloud. Built for trusted local networks only (traffic is signed but not encrypted).
- **Versioned JSON backup & restore** — take your data anywhere, with all-or-nothing restore.
- **Three languages, three themes** — English, Русский, 简体中文; dark, light or system theme; interface scale 100–200%.

## 📦 Install

Grab the current build from **[Releases → latest](https://github.com/invisiblelevel/35mm-club/releases/latest)**.

| Platform | Asset to download | Notes |
| :-- | :-- | :-- |
| 🖥️ **Windows 10/11** (x64) | `…_x64-setup.exe` (NSIS); an `.msi` is also built | Run the installer and pick your language. Installs for all users; WebView2 is set up automatically if it's missing. |
| 🤖 **Android 8.0+** | `…_android.apk` | Allow "install from unknown sources" for your browser or file manager. If the release was built without signing secrets, the asset is named `…_android-debug.apk` — it installs, but treat it as a test build. |
| 🐧 **Linux** (x64) | `.AppImage`, `.deb`, `.rpm` | AppImage: `chmod +x` and run (may need `libfuse2`). Debian/Ubuntu: `sudo apt install ./….deb`. Fedora/openSUSE: `sudo dnf install ./….rpm`. Built on Ubuntu 22.04 (glibc 2.35). |
| 🍎 **macOS** (universal: Apple Silicon + Intel) | `.dmg` | Open the DMG and drag **35mm Club** to Applications. The build is unsigned and not notarized: right-click the app → **Open**, or allow it in **System Settings → Privacy & Security → Open Anyway**. |

> **First launch** needs internet to fetch metadata; after that your library, diary and achievements work offline.
> **Upgrading?** Export a backup from **Settings → Backup** first — good practice before any release.

## 🧱 Tech stack

| Layer | What we use |
| :-- | :-- |
| Shell | **Tauri 2.12** (Rust) — small native bundles for Windows, macOS, Linux and Android |
| UI | **SvelteKit 2 + Svelte 5** (runes), TypeScript, Tailwind CSS 4, Vite 8 |
| Storage | **SQLite** via `rusqlite` (bundled) — a single local database |
| Sync | mDNS discovery on the local network, Ed25519 device identities, CRDT-based record merging |
| Metadata | TMDB, Shikimori, AniList, Bangumi · Iconify for achievement icons |
| Extras | canvas-confetti, Lucide icons, Geist & Inter fonts |

## 🔐 Data, privacy & sync

**Your data stays with you.** 35mm Club has no accounts, no analytics and no telemetry, and the developer never receives your library.

- **Where your data lives**
  - Windows: `%APPDATA%\com.invisiblelevel.thirtyfivemmclub\35mm_club.db`
  - macOS: `~/Library/Application Support/com.invisiblelevel.thirtyfivemmclub/35mm_club.db`
  - Linux: `~/.local/share/com.invisiblelevel.thirtyfivemmclub/35mm_club.db`
  - Android: the app's private internal storage — use **Settings → Backup → Export** to get a copy.
- **Outbound requests:** only to TMDB, Shikimori, AniList and Bangumi for metadata, and to `api.iconify.design` for icon artwork. Your library contents are not sent.
- **Wi-Fi sync is for trusted local networks.** Devices talk directly to each other and sign the handshake with Ed25519 keys; there is no end-to-end encryption and no cloud relay. Don't use it on public or shared networks.
- **Backups are plain JSON.** They contain your full library and progress — store them privately.
- **Stable identifier:** `com.invisiblelevel.thirtyfivemmclub` was not changed for 1.4.0, so the data folder keeps working after the app is renamed to **35mm Club**.

Read the full [Privacy Policy](PRIVACY.md).

## 🛠️ Build from source

**Prerequisites:** [Node.js](https://nodejs.org/) 22 LTS or newer, stable [Rust](https://rustup.rs/) (1.85+ for edition 2024), and the [Tauri 2 system dependencies](https://v2.tauri.app/start/prerequisites/) for your OS. On Debian/Ubuntu install `libwebkit2gtk-4.1-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `patchelf` and `libgtk-3-dev` (plus `rpm` and `libfuse2` to build the RPM and AppImage bundles).

```bash
git clone https://github.com/invisiblelevel/35mm-club.git
cd 35mm-club

cp .env.example .env          # Windows PowerShell: Copy-Item .env.example .env
npm install

npm run tauri dev             # run in development
npm run tauri build           # build desktop bundles
```

Desktop installers land in `src-tauri/target/release/bundle/`.

**The TMDB key.** `.env.example` contains `TMDB_API_KEY=your_key`; get a free v3 key from [TMDB](https://www.themoviedb.org/settings/api). `src-tauri/build.rs` reads `.env` (or the process environment) at compile time and bakes the key into the binary. `.env` is git-ignored — never commit it. Without a key, TMDB-backed metadata and search won't work. Use your own key, not the maintainer's.

**macOS universal build**

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
npm run tauri build -- --target universal-apple-darwin
```

**Android APK**

```bash
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
npx tauri android init
npx tauri android build --apk
```

You'll need JDK 17, the Android SDK and an NDK (the release workflow uses NDK r29). The universal APK is written under `src-tauri/gen/android/app/build/outputs/apk/`. For a signed release build, add a keystore and `src-tauri/gen/android/keystore.properties` as described in the [Tauri Android signing guide](https://v2.tauri.app/distribute/sign/android/).

### Release automation

Pushing a tag that starts with `v` (for example `v1.4.0`) runs [`.github/workflows/release.yml`](.github/workflows/release.yml):

1. **prepare** creates a draft GitHub release for the tag (or reuses one).
2. **desktop** builds Windows NSIS/MSI, Linux AppImage/DEB/RPM and the macOS universal DMG in parallel.
3. **android** generates the Android project with `tauri android init --ci`, restores the multicast permissions Wi-Fi sync needs, builds the universal APK and uploads it.
4. **publish** checks that every platform's asset is attached, then publishes the release. If any build fails, the release stays a draft.

Add these repository secrets under **Settings → Secrets and variables → Actions**:

| Secret | Required | Purpose |
| :-- | :-- | :-- |
| `TMDB_API_KEY` | Recommended | TMDB v3 key compiled into every binary. Without it, metadata and search can't be fetched. |
| `ANDROID_KEYSTORE_BASE64` | Optional | Base64 of your Android upload keystore, e.g. `base64 -w0 upload-keystore.jks`. |
| `ANDROID_KEYSTORE_PASSWORD` | Optional | Keystore password. |
| `ANDROID_KEY_ALIAS` | Optional | Key alias. |
| `ANDROID_KEY_PASSWORD` | Optional | Key password. |

If all four Android signing secrets are present, the APK is signed and published as `35mm-Club_<version>_android.apk`; otherwise the workflow builds a debug-signed APK named `35mm-Club_<version>_android-debug.apk`, so the release still succeeds. `GITHUB_TOKEN` is provided automatically (the workflow requests `contents: write`). Keystores are never committed. To rebuild a release manually, run the **Release** workflow with an existing tag.

## 🤝 Contributing

Contributions are welcome — bug reports, fixes, translations and feature ideas alike.

1. Open an [issue](https://github.com/invisiblelevel/35mm-club/issues) first for bigger changes, so we can agree on the approach.
2. Fork, branch, make your change and keep it focused.
3. Run `npm run check` and, where relevant, `npm run build` before opening a pull request.
4. Never commit `.env`, keystores, exported backups or your `35mm_club.db`.

Translations live in `src/lib/i18n/locales/`. Found a clumsy phrase in English, Russian or Chinese? A PR with just that is welcome.

## ⭐ Support the project

35mm Club is free and open source, built in spare time. If it makes your movie nights better:

- ⭐ **[Star the repository](https://github.com/invisiblelevel/35mm-club/stargazers)** — it helps other film lovers find the project.
- 🐛 [Report a bug or request a feature](https://github.com/invisiblelevel/35mm-club/issues).
- 💬 Tell a friend who still keeps a spreadsheet of films.

## 🙏 Credits & license

- Metadata: [TMDB](https://www.themoviedb.org/), [Shikimori](https://shikimori.one/), [AniList](https://anilist.co/), [Bangumi](https://bgm.tv/). This product uses the TMDB API but is not endorsed or certified by TMDB.
- Built with [Tauri](https://tauri.app/), [SvelteKit](https://svelte.dev/), [Svelte](https://svelte.dev/), [Tailwind CSS](https://tailwindcss.com/), [Lucide](https://lucide.dev/), [Iconify](https://iconify.design/), [canvas-confetti](https://github.com/catdad/canvas-confetti) and [Fontsource](https://fontsource.org/).
- Fonts: Geist and Inter.
- Author: **INV.LVL** · [@invisiblelevel](https://github.com/invisiblelevel)
- Licensed under [MIT](LICENSE). Use it, fork it, improve it.

---

## Русский

**35mm Club** — локальный трекер фильмов, сериалов и аниме с XP, званиями, ачивками и кокардой. Все данные хранятся на твоём устройстве: без аккаунтов, облака, рекламы и телеметрии.

Добавляй тайтлы, отмечай серии, ставь оценки и веди дневник — приложение само превратит это в опыт, десять воинских званий и 300+ достижений. Интерфейс полностью переведён на русский, английский и упрощённый китайский.

### Что нового в 1.4.0

- 💾 **Бэкап v2** — версионированный JSON со всеми пользовательскими данными и импортом в одной транзакции (всё или ничего). Старые бэкапы v1 читаются, но то, чего в них не было (прогресс сериалов, заметки), из них не восстановить.
- 📒 **XP-леджер** — повторные действия идемпотентны: одна и та же серия или смена статуса не принесёт XP дважды. Качели статусов и переотметки больше не фармят опыт.
- 🔐 **Крепче синхронизация** — входящие изменения проверяются, сообщения подписываются в рамках сессии, удаления оставляют tombstone'ы, а новое устройство требует явного подтверждения на **обоих** устройствах.
- 🔗 **Аниме-ссылки** — починены повреждённые ссылки, из-за которых ломались страницы аниме.
- 👯 **Дубликаты** — исправлены баги с дублированием тайтлов.
- 🌍 **i18n** — вычитка и исправления переводов на всех трёх языках.
- 🎡 **Новая рулетка** — обновлённый дизайн «Что посмотреть?».
- ⭐ **Звезда на GitHub** — в окне поддержки появилась кнопка, чтобы поставить проекту звезду.
- 💻 **Больше платформ** — к Windows и Android добавились macOS (universal) и Linux.

### Установка

Скачай свежий релиз со страницы **[Releases → latest](https://github.com/invisiblelevel/35mm-club/releases/latest)**.

| Платформа | Что скачать | Заметки |
| :-- | :-- | :-- |
| 🖥️ **Windows 10/11** (x64) | `.exe` (NSIS); также собирается `.msi` | Запусти установщик и выбери язык. Устанавливается для всех пользователей; WebView2 доустанавливается при необходимости. |
| 🤖 **Android 8.0+** | `…_android.apk` | Разреши установку из неизвестных источников. Если релиз собран без секретов подписи, файл называется `…_android-debug.apk` — это отладочная сборка. |
| 🐧 **Linux** (x64) | `.AppImage`, `.deb`, `.rpm` | AppImage: `chmod +x` и запустить (иногда нужен `libfuse2`). Debian/Ubuntu: `sudo apt install ./файл.deb`. Fedora/openSUSE: `sudo dnf install ./файл.rpm`. Сборка сделана на Ubuntu 22.04. |
| 🍎 **macOS** (universal: Apple Silicon + Intel) | `.dmg` | Перетащи **35mm Club** в «Программы». Сборка не подписана и не нотаризована: правый клик по приложению → **Открыть** (или «Системные настройки → Конфиденциальность и безопасность → Открыть всё равно»). |

> **Первый запуск:** нужен интернет, чтобы загрузить метаданные. После этого библиотека, дневник и ачивки работают офлайн. Перед обновлением сделай бэкап: **Настройки → Резервная копия → Экспорт данных**.

### Приватность и синхронизация

- Данные лежат локально: Windows — `%APPDATA%\com.invisiblelevel.thirtyfivemmclub\35mm_club.db`, macOS — `~/Library/Application Support/com.invisiblelevel.thirtyfivemmclub/35mm_club.db`, Linux — `~/.local/share/com.invisiblelevel.thirtyfivemmclub/35mm_club.db`, Android — приватное хранилище приложения.
- Наружу уходят только запросы метаданных к TMDB, Shikimori, AniList и Bangumi и за иконками к Iconify. Содержимое твоей библиотеки никуда не отправляется.
- **Wi-Fi-синхронизация — только для доверенных локальных сетей.** Устройства общаются напрямую, без облака и релея; для идентификации используются ключи Ed25519. Трафик **не** имеет end-to-end шифрования.
- Бэкапы — обычный JSON со всей библиотекой; храни их в приватном месте.
- Идентификатор `com.invisiblelevel.thirtyfivemmclub` не менялся, поэтому папка с данными сохраняется при обновлении до версии с именем «35mm Club».

### Сборка из исходников

Нужны [Node.js](https://nodejs.org/) 22 LTS+, стабильный [Rust](https://rustup.rs/) и [системные зависимости Tauri 2](https://v2.tauri.app/start/prerequisites/).

```bash
git clone https://github.com/invisiblelevel/35mm-club.git
cd 35mm-club
cp .env.example .env          # вписать свой TMDB API-ключ
npm install
npm run tauri dev             # запуск в режиме разработки
npm run tauri build           # сборка десктопных пакетов
```

`TMDB_API_KEY` из `.env` (или переменной окружения) вшивается в бинарник на этапе компиляции через `src-tauri/build.rs`; сам `.env` в git не попадает. Инструкции для macOS universal и Android APK — в английской части выше, там же описаны секреты релизного workflow.

### Лицензия и автор

[MIT](LICENSE) · **INV.LVL** · [@invisiblelevel](https://github.com/invisiblelevel)

Если 35mm Club тебе полезен, поставь ⭐ [репозиторию на GitHub](https://github.com/invisiblelevel/35mm-club/stargazers) — это помогает проекту.

---

## 中文

**35mm Club** 是一款本地优先的电影、剧集与动漫追踪应用：经验值、军衔、300+ 成就、勋表，以及局域网设备间的 Wi-Fi 同步。所有数据都保存在你设备上的单个 SQLite 文件中——没有账号、没有云端、没有遥测。

支持 English / Русский / 简体中文，提供深色、浅色与跟随系统主题。1.4.0 带来了更安全的备份 v2、防止重复刷取的经验值账本、强化的同步流程与全新的轮盘界面，并新增 macOS 与 Linux 版本。

从 [Releases](https://github.com/invisiblelevel/35mm-club/releases/latest) 下载适合你平台的安装包。Wi-Fi 同步仅适用于可信的本地网络（流量未做端到端加密）。完整说明请阅读上方的 English 部分。

---

<p align="center"><sub>🎬 35mm Club — your cinema, your rules.</sub></p>
