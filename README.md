# MTUI

**Your music, in the terminal.**

A lightweight YouTube Music player with cover art, lyrics, playlists, and controls you can click. Free and open source, built with Rust, with prebuilt Windows and Linux downloads. macOS builds from source.

**[Download for Windows](https://github.com/lightzgls/mtui/releases/latest)** · [Linux installation](docs/usage.md#installation) · [See it in action](#preview) · [Usage guide](docs/usage.md) · [Report an issue](https://github.com/lightzgls/mtui/issues)

[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Flightzgls%2Fmtui%2Fdownload-stats%2Fbadge.json)](https://github.com/lightzgls/mtui/tree/download-stats) [![Repository views](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Flightzgls%2Fmtui%2Fdownload-stats%2Fviews-badge.json)](https://github.com/lightzgls/mtui/tree/download-stats)

![MTUI playing music in a terminal, with pixel cover art, a queue, lyrics, and playback controls](assets/previews/v0.12.1/player.png)

- **Mouse or keyboard.** Click to select a song, double-click or press Enter to play, and drag to seek or reorder upcoming songs.
- **More than a track list.** Browse Home, build a queue, and follow lyrics alongside cover art that sets the player's colors.
- **Easy to try.** Prebuilt Windows and Linux downloads include sign-in; no Rust setup needed. Search and playback work without signing in.

First launch needs an internet connection to download playback tools. MTUI is an independent project, unaffiliated with YouTube or Google.

## Preview

**Home**: pick up where you left off, with the current song and queue beside it.

![Home shelves with the Now Playing panel and queue](assets/previews/v0.12.1/home.png)

**Search**: find songs, artists, albums, playlists, and videos in one place.

![Search results for an artist, with songs and albums](assets/previews/v0.12.1/search.png)

**Artists**: top songs, albums, singles, and videos on one page.

![Artist page with top songs, albums, singles, and videos](assets/previews/v0.12.1/artist.png)

**Downloads**: pause, skip, reorder, or retry songs, and choose how many download at once.

![Downloads panel with songs downloading and waiting](assets/previews/v0.12.1/downloads.png)

**Offline**: play what you downloaded, sorted by title, artist, album, or newest.

![Offline library sorted by album](assets/previews/v0.12.1/offline-albums.png)

**Colors**: follow the cover, or keep Mint, Blue, Amber, Neutral, or High contrast.

![The player using the fixed Blue color](assets/previews/v0.12.1/color-blue.png)

## Features

- Search songs, artists, albums, playlists, and videos; browse personalized Home and saved playlists.
- Expand an artist's Top songs or play the full available list; follow linked artist names from playlists, Library, and Related.
- Native AAC playback, queue management, seeking, shuffle, repeat, and audio output selection.
- Like songs, share links, save to playlists, and sync listening history with your signed-in account.
- Lyrics, including synced lyrics when available, plus comments and related music.
- Solid colors drawn from the cover, pixel or ASCII artwork, and keyboard and mouse navigation.
- Optional key hints beside controls, a shared song action menu, and a cleaner player without repeated song details or page totals.
- Optional Discord Rich Presence and Windows tray controls. Reopening MTUI restores the running session.
- Windows media controls and Linux MPRIS publish the track, artist, playback state, and timeline; desktop widgets and media keys control the same player.
- A single mint strip app icon, with a tray animation that reflects playing, paused, and stopped states.

## Install

**Windows**: download **MTUI-<version>-Setup-x64.exe** from the [latest release](https://github.com/lightzgls/mtui/releases/latest). The Windows installer requires no administrator permission. A single portable executable is also available.

**Linux (x64)**: run the installer as your normal user:

```sh
curl -fsSL https://github.com/lightzgls/mtui/releases/latest/download/install.sh | bash
```

The installer detects Debian/Ubuntu, Fedora, Arch, and openSUSE, verifies the download, and installs both the player and sign-in helper. Only missing system libraries need `sudo`; no Rust or compiler is needed. MTUI is installed for your user so in-app updates need no root access. Prebuilt Linux releases require glibc 2.34+; ARM and Alpine/musl need separate builds. A `.deb` and manual archive are also available. See the [Linux installation guide](docs/usage.md#installation), including how to inspect the script before running it.

After installing, open a new terminal and type **`mtui`**. To uninstall, close MTUI and run **`mtui-uninstall`**. This removes the app and **all MTUI data**, including settings, saved sign-in sessions, history, logs, caches, and downloaded playback tools.

MTUI updates itself: it downloads new versions in the background and installs them when you close it. Turn this off with **Settings → Automatic updates**, or open **Settings → Updates** to install a newer version at once. This works on Windows and writable Linux installations, independently of the Linux distribution. System-managed Linux packages still use their package manager. Settings label their platform support; tray controls remain Windows-only. See the [settings support table](docs/usage.md#settings-support) and [upgrade instructions](docs/usage.md#installation) for older Linux copies.

On first launch, MTUI downloads missing playback tools: yt-dlp, a supported JavaScript runtime, and the bgutil PO-token provider. FFmpeg is only needed for MP3 and FLAC downloads, and MTUI offers to install it (up to 30 MB) the first time you choose one. Setup needs an internet connection. Sign-in uses Microsoft Edge WebView2 on Windows and WebKitGTK on Linux; playback runs without a browser window.

Measurements from v0.11.4: a fresh Windows 11 setup downloads about **90 MB** including playback tools. Ubuntu 24.04 Desktop needs about **103 MB** via `.deb` or **104 MB** via curl, including sign-in. Minimal systems and other distributions may need additional system libraries. See [download measurements and exclusions](docs/usage.md#first-launch-downloads).

Search and playback work without an account. Press **M** or open **Menu → Account & Sessions** to sign in for personalized Home and radio queues, playlists, likes, and listening-history sync. YouTube account history must be enabled for history writes.

MTUI silently refreshes your saved browser session before loading Home at startup. It renews every 48 hours while running, including in the tray, and recovers early after authentication failures. Temporary failures retry quietly with a cooldown. A sign-in window appears only when Google requires verification.

Settings and sessions live in `%APPDATA%\mtui` on Windows, or `$XDG_CONFIG_HOME/mtui` (default `~/.config/mtui`) on Linux/macOS. Downloaded tools are kept separately in `%LOCALAPPDATA%\mtui` or `$XDG_CACHE_HOME/mtui` (default `~/.cache/mtui`). Upgrades preserve your data. See the [usage guide](docs/usage.md) for setup and platform details.

## Controls

| Key | Action |
|---|---|
| `/` | Search |
| Arrows / `hjkl`, `Enter` | Navigate and open or play |
| `Space`, `n` / `p` | Pause/resume, next/previous track |
| `+` / `-`, `m` | Volume in 5% steps, mute |
| `Tab` / `1`–`4` | Queue, Lyrics, Related, Comments |
| `Ctrl-K`, `Ctrl-P` | App menu, playback actions |
| `S`, `?` | Settings, full keyboard help |
| `Esc`, `q` | Back, quit |

Click cards, links, tabs, and player controls. Artist sections have mouse paging, and Related shows artwork cards. Drag the progress bar to seek; use the volume −/+ buttons or wheel over volume for 5% steps. Closing the Windows window continues playback in the tray. **End task**, **Menu → Quit**, and the tray's Quit command exit the player.

## Resource use

![Windows Task Manager showing two MTUI processes using 25.3 MB total](assets/previews/resource-usage.png)

Task Manager snapshot of MTUI v0.11.4 during playback: **25.3 MB total across two MTUI processes**, with **0.3% CPU at capture**. Usage varies with playback, artwork, sign-in, and helper tools; this is one snapshot, not a long-session benchmark.

## Development

Use current stable Rust. Windows uses the MSVC toolchain; Linux needs the [source-build dependencies](docs/usage.md#building-from-source).

```sh
cargo build --release --locked --bins
cargo test --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Windows output: `target/release/mtui.exe`. Linux/macOS output: `target/release/mtui` and `mtui-sign-in`, which must be installed together. Official Windows builds also statically link the Visual C++ runtime; see the [release guide](docs/releasing.md) for packaging and verification. Live network/account tests are ignored by default. Focused pull requests and bug reports are welcome.

For isolated smoke, full, and repeated test runs, use `./scripts/test.ps1`.
See the [testing guide](docs/testing.md). The runner keeps logs and
a JSON summary under `target/test-runs/` and leaves live/account tests ignored.

See the [architecture guide](docs/architecture.md) for module ownership,
the source layout, and refactoring conventions.

## Acknowledgments and references

[Pear Desktop](https://github.com/pear-devs/pear-desktop) was the main inspiration for MTUI's listening experience. Thank you to the Pear Desktop team, and to the maintainers and contributors whose work supports this project:

- [YouTube Music](https://music.youtube.com/) and [Spotify](https://open.spotify.com/) — references for browsing, navigation, and player layout.
- [ytmusicapi](https://github.com/sigma67/ytmusicapi) and [YouTube.js](https://github.com/LuanRT/YouTube.js) — implementation references for YouTube Music requests, account actions, and playlist parsing.
- [Lavalink YouTube Source](https://github.com/lavalink-devs/youtube-source) — a reference for playback reliability research.
- [yt-dlp](https://github.com/yt-dlp/yt-dlp) and [bgutil-ytdlp-pot-provider](https://github.com/Brainicism/bgutil-ytdlp-pot-provider) — stream extraction fallback and PO-token support.
- [FFmpeg](https://ffmpeg.org/) and [ffmpeg-static](https://github.com/eugeneware/ffmpeg-static) — MP3 and FLAC conversion, and the builds MTUI installs for it.
- [LRCLIB](https://lrclib.net/) — community lyrics and synchronized timing fallback.
- [Ratatui](https://ratatui.rs/) and [Crossterm](https://github.com/crossterm-rs/crossterm) — the terminal interface; [Rodio](https://github.com/RustAudio/rodio) and [Symphonia](https://github.com/pdeljanov/Symphonia) — native audio playback and decoding.
- [Tokio](https://tokio.rs/), [Reqwest](https://github.com/seanmonstar/reqwest), [wry](https://github.com/tauri-apps/wry), and [tao](https://github.com/tauri-apps/tao) — background work, networking, and native sign-in.
- [Best-README-Template](https://github.com/othneildrew/Best-README-Template) — the initial documentation structure.

## License

[MIT](LICENSE). External playback tools have their own licenses, including the GPL-3.0 bgutil provider and FFmpeg builds. MTUI is an unofficial personal project, unaffiliated with YouTube, Google, or Discord.
