# MTUI

**Your music, in the terminal.**

A lightweight YouTube Music player with cover art, lyrics, playlists, and controls you can click. Free and open source, built with Rust, with prebuilt Windows and Linux downloads. macOS builds from source.

**[Download v0.13.1 for Windows](https://github.com/lightzgls/mtui/releases/tag/v0.13.1)** · [Install on Linux](#install) · [See it in action](#preview) · [Usage guide](docs/usage.md) · [Report an issue](https://github.com/lightzgls/mtui/issues)

[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Flightzgls%2Fmtui%2Fdownload-stats%2Fbadge.json)](https://github.com/lightzgls/mtui/tree/download-stats) [![Repository views](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Flightzgls%2Fmtui%2Fdownload-stats%2Fviews-badge.json)](https://github.com/lightzgls/mtui/tree/download-stats)

![MTUI playing music in a terminal, with pixel cover art, a queue, lyrics, and playback controls](assets/previews/v0.12.1/player.png)

> [!NOTE]
> **This page describes MTUI v0.13.1, which is still a pre-release.** The latest full release is [v0.11.11](https://github.com/lightzgls/mtui/releases/tag/v0.11.11). It cannot save songs, has no Offline library, fixed colors, or automatic updates, and needs yt-dlp and more memory.

- **Mouse or keyboard.** Click to select a song, double-click or press Enter to play, and drag to seek or reorder upcoming songs.
- **More than a track list.** Browse Home, build a queue, and follow lyrics alongside cover art that sets the player's colors.
- **Easy to try.** Prebuilt Windows and Linux downloads include sign-in; no Rust setup needed. Search and playback work without signing in.

> [!NOTE]
> **Disclaimer**
>
> MTUI is an unofficial personal project with no connection to Google or YouTube. **If you use it, you do so at your own responsibility.** That includes following YouTube's terms and the copyright law where you live. It comes without any warranty; see the [license](LICENSE).
>
> Google, YouTube, and YouTube Music are trademarks of Google LLC.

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

- Search songs, artists, albums, playlists, videos, and podcasts; browse personalized Home and saved playlists.
- Expand an artist's Top songs or play the full available list; follow linked artist names from playlists, Library, and Related.
- Save songs as M4A, MP3, or FLAC and play them offline. Pause, skip, reorder, or retry downloads; the queue survives closing MTUI.
- Native AAC playback, live streams, queue management, seeking, shuffle, repeat, and audio output selection.
- Like songs, share links, save to playlists, and sync listening history with your signed-in account.
- Lyrics, including synced lyrics when available, plus comments and related music.
- Solid colors drawn from the cover or one you choose, pixel or ASCII artwork, and keyboard and mouse navigation.
- Optional key hints beside controls, a shared song action menu, and a cleaner player without repeated song details or page totals.
- Optional Discord Rich Presence and Windows tray controls. Reopening MTUI restores the running session.
- Windows media controls and Linux MPRIS publish the track, artist, playback state, and timeline; desktop widgets and media keys control the same player.
- A single mint strip app icon, with a tray animation that reflects playing, paused, and stopped states.

## Install

**Windows**: download **MTUI-0.13.1-Setup-x64.exe** from the [v0.13.1 release](https://github.com/lightzgls/mtui/releases/tag/v0.13.1). The Windows installer requires no administrator permission. A single portable executable is also available.

**Linux (x64)**: run the installer as your normal user:

```sh
curl -fsSL https://github.com/lightzgls/mtui/releases/download/v0.13.1/install.sh | bash -s -- --version 0.13.1
```

**Prefer the latest full release?** Get [v0.11.11](https://github.com/lightzgls/mtui/releases/tag/v0.11.11) for Windows, or run this on Linux:

```sh
curl -fsSL https://github.com/lightzgls/mtui/releases/latest/download/install.sh | bash
```

The Linux installer detects Debian/Ubuntu, Fedora, Arch, and openSUSE, verifies the download, and installs both the player and sign-in helper. Only missing system libraries need `sudo`; no Rust or compiler is needed. MTUI is installed for your user so in-app updates need no root access. Prebuilt Linux releases require glibc 2.34+; ARM and Alpine/musl need separate builds. A `.deb` and manual archive are also available. See the [Linux installation guide](docs/usage.md#installation), including how to inspect the script before running it.

After installing, open a new terminal and type **`mtui`**. To uninstall, close MTUI and run **`mtui-uninstall`**. This removes the app and **all MTUI data**, including settings, saved sign-in sessions, history, logs, caches, and tools that older versions downloaded.

MTUI updates itself to new full releases: it downloads them in the background and installs them when you close it. Turn this off with **Settings → Automatic updates**, or open **Settings → Updates** to install a newer version at once. This works on Windows and writable Linux installations, independently of the Linux distribution. System-managed Linux packages still use their package manager. Settings label their platform support; tray controls remain Windows-only. See the [settings support table](docs/usage.md#settings-support) and [upgrade instructions](docs/usage.md#installation) for older Linux copies.

Playing and saving music, including as MP3 or FLAC, need nothing besides MTUI. Sign-in uses Microsoft Edge WebView2 on Windows and WebKitGTK on Linux; playback runs without a browser window. Minimal Linux systems may need additional system libraries.

Settings and sessions live in `%APPDATA%\mtui` on Windows, or `$XDG_CONFIG_HOME/mtui` (default `~/.config/mtui`) on Linux/macOS. Upgrades preserve your data. MTUI no longer uses the helper tools that versions up to 0.12.1 downloaded, so you can delete them after updating. They are in `%LOCALAPPDATA%\mtui\bin`, or `mtui/bin` in your cache folder on Linux/macOS. See the [usage guide](docs/usage.md) for setup and platform details.

## Account

Search and playback work without an account. Press **M** or open **Menu → Account & Sessions** to sign in for personalized Home and radio queues, playlists, likes, and listening-history sync. YouTube account history must be enabled for history writes.

**Staying signed in.** While MTUI is open, it renews your sign-in with a small request to YouTube every ten minutes, as an open YouTube tab does. After a long break, for example a night with MTUI closed, that is not enough. MTUI then runs the sign-in window out of sight for a few seconds, and your sign-in works again. It asks you to sign in again only when Google does, for example after you change your password.

**Age-restricted songs** play once you are signed in, because YouTube gives them only to accounts. To keep your account out of playback entirely, turn off **Settings → Play age-restricted songs**. Songs that need YouTube Premium do not play.

**Downloads** never use your account, so age-restricted songs cannot be saved.

## Controls

| Key | Action |
|---|---|
| `/` | Search |
| Arrows / `hjkl`, `Enter` | Navigate and open or play |
| `Space`, `n` / `p` | Pause/resume, next/previous track |
| `+` / `-`, `m` | Volume in 5% steps, mute |
| `Tab` / `1`–`4` | Queue, Lyrics, Related, Comments |
| `Ctrl-K`, `Ctrl-P` | App menu, playback actions |
| `Ctrl-D` | Download the selected song |
| `M` | Sign in |
| `S`, `?` | Settings, full keyboard help |
| `Esc`, `q` | Back, quit |

Click cards, links, tabs, and player controls. Artist sections have mouse paging, and Related shows artwork cards. Drag the progress bar to seek; use the volume −/+ buttons or wheel over volume for 5% steps. Closing the Windows window continues playback in the tray. **End task**, **Menu → Quit**, and the tray's Quit command exit the player.

## Resource use

MTUI plays and saves music by itself, without a browser or any other helper program. Only signing in, and renewing a sign-in after a long break, need a browser window.

| While you… | Memory |
|---|---|
| look at Home, nothing playing | around 10 MB |
| play a song | around 15 MB |
| play with synced lyrics, or a live stream | around 15 MB |
| search and browse while a song plays | around 17 MB |
| save songs while a song plays | around 25 MB |
| search, skip, and save songs all at once | around 35 MB |
| sign in | around 150 MB, until the window closes |
| come back after a long break, signed in | around 90 MB, for about 5 seconds |

Memory is the most MTUI reached, rounded, and does not include the terminal. Measured on Windows 11. Linux, macOS, and playing with the window closed have not been measured.

Your numbers depend on your terminal, artwork style, and cover size. Versions up to 0.12.1 need far more, because they run yt-dlp and other tools. To measure it yourself, see the [testing guide](docs/testing.md#measuring-memory).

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
- [yt-dlp](https://github.com/yt-dlp/yt-dlp) — a reference for how YouTube delivers audio.
- [LRCLIB](https://lrclib.net/) — community lyrics and synchronized timing fallback.
- [Ratatui](https://ratatui.rs/) and [Crossterm](https://github.com/crossterm-rs/crossterm) — the terminal interface; [Rodio](https://github.com/RustAudio/rodio) and [Symphonia](https://github.com/pdeljanov/Symphonia) — native audio playback and decoding.
- [Tokio](https://tokio.rs/), [Reqwest](https://github.com/seanmonstar/reqwest), [wry](https://github.com/tauri-apps/wry), and [tao](https://github.com/tauri-apps/tao) — background work, networking, and native sign-in.
- [Best-README-Template](https://github.com/othneildrew/Best-README-Template) — the initial documentation structure.

## License

[MIT](LICENSE). MTUI is an unofficial personal project, unaffiliated with YouTube, Google, or Discord.
