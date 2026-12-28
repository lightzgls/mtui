# Installation and usage

[Back to the README](../README.md)

## Getting Started

### Prerequisites

**Windows** — nothing to install. The executable is self-contained, and
personalized Home sign-in uses the Microsoft Edge WebView2 runtime included with
current Windows installations. Official builds statically link the Visual C++
runtime, so no separate Visual C++ redistributable is required. Older or stripped
Windows images without WebView2 must install that runtime separately.

**Linux** — prebuilt x86-64 packages include both MTUI and its sign-in helper.
The curl installer installs missing audio, TLS, and WebKitGTK runtime libraries
through your distribution's package manager. Rust and development packages are
only needed when building from source. Prebuilt binaries require glibc 2.34+
and x86-64; Alpine/musl and ARM need separate builds. A graphical desktop is
needed for the sign-in window.

**macOS** — install the Xcode command-line tools and Rust. WKWebView is provided
by macOS.

### Installation

> **Note:** this guide describes MTUI v0.13.2, a pre-release. The links and
> commands below install the latest full release, v0.11.11, which does not have
> everything described here. To install v0.13.2, follow the
> [README](../README.md#install).

**Windows** — download and run `MTUI-<version>-Setup-x64.exe` from the
[latest release](https://github.com/lightzgls/mtui/releases/latest). The
per-user installer needs no administrator permission. It gives MTUI a stable
home under `%LOCALAPPDATA%\Programs\MTUI`, adds Start-menu and uninstall
entries, and offers an optional desktop shortcut.

Upgrading or uninstalling the program does not erase account sessions,
preferences, or listening history in `%APPDATA%\mtui`. An existing portable
copy uses that same data automatically. A standalone portable executable is
still attached to each release for users who explicitly want one.

On Windows v0.10.0 and later, open **Settings → Updates** and check for a newer
stable release. Select **Update to v…** to download it and restart MTUI after
installation. The updater displays progress, verifies the release's SHA-256
checksum, and preserves your account data and settings. Installed copies update
in their existing directory; portable copies replace their current executable.
Playback stops for the restart. A failed download leaves the running app intact.

**Automatic updates** are on by default on Windows and Linux. Once a day MTUI
looks for a newer stable release, downloads it in the background and installs it
after you close MTUI, so playback is never interrupted. To install a downloaded
update at once, select **Settings → Updates**. To update only when you choose,
turn off **Settings → Automatic updates**. Copies you build from source are never
replaced automatically.

**Linux (x64, recommended)** — run without `sudo`:

```sh
curl -fsSL https://github.com/lightzgls/mtui/releases/latest/download/install.sh | bash
```

The same command detects Debian/Ubuntu (including compatible derivatives),
Fedora, Arch/Manjaro, and openSUSE. It downloads a prebuilt archive with both
MTUI and its sign-in helper, checks its SHA-256 against the pinned release's
`SHA256SUMS`, and installs missing runtime libraries using APT, DNF, pacman,
or Zypper. No repository clone, Rust toolchain, or compiler is downloaded.
Package managers show their dependency transaction before you confirm it.
When libraries are missing, Arch uses `pacman -Syu --needed` so refreshing the
database does not create an unsupported partial upgrade. This may also update
existing system packages; review the download size before confirming. No package
manager is invoked when both executables can already load their libraries.

MTUI is installed under `~/.local/lib/mtui`, with shortcuts in `~/.local/bin`
and a terminal launcher in the application menu. Open a new terminal and type
`mtui`. The installer adds a managed PATH block for Bash, Zsh, Fish, and POSIX
login shells. It preserves existing startup-file contents and does not add
duplicate blocks when reinstalled. To run from the terminal used for installation
immediately, use `export PATH="$HOME/.local/bin:$PATH"` (Bash/Zsh).
An existing unrelated `~/.local/bin/mtui` is not overwritten; move that older
installation aside before switching. Account sessions, settings, and cached
tools are kept separately and are not changed.

To inspect the script first:

```sh
curl -fSL https://github.com/lightzgls/mtui/releases/latest/download/install.sh -o install.sh
less install.sh
bash install.sh
```

Options: `bash install.sh --version 0.13.2` installs exactly that version, which
is also how to get a pre-release;
`--yes` accepts package-manager confirmations, including Arch system updates;
`--skip-deps` only works when
all runtime libraries are already available. Other glibc distributions can use
the installer if those libraries are installed, but automatic dependency setup
is limited to the families above. Immutable desktops with missing libraries
must provide them on the host or use Distrobox; the installer does not change
their base image.

Open **Settings → Updates** to check for a newer stable version, then select
**Update to v…**. On Linux the updater is distribution-independent: it verifies
the archive, stages and checks both executables, closes the UI, replaces both,
and restarts in the same terminal. A failed download or compatibility check
leaves the running copy intact; failed replacement or restart restores both old
executables. Your settings, sign-in and songs are kept. Updating
does not silently upgrade system libraries; rerun the installer if a future
version needs additional ones.

Only writable Linux installations can self-update. For a root-owned `.deb`,
use APT, or switch once to the curl installer for per-user updates. This Linux
update support is included in v0.11.4 and the refreshed v0.11.3 binaries. Original
Linux v0.11.3 copies need one manual installation with the command above first.
Refreshed per-user Linux v0.11.3 copies and v0.11.4 copies can update in-app to
newer stable versions. Windows v0.10.0 and later can also update in-app,
including original v0.11.3 copies.

When updating an older Linux installation through Settings, run the installer
once to add the new `mtui-uninstall` command and terminal PATH configuration.
The in-app updater replaces the player and sign-in binaries; the installer sets
up these additional terminal commands.

To uninstall, close MTUI and run:

```sh
mtui-uninstall
```

This removes **all local MTUI data**: settings, saved account sessions and browser
profiles, listening history, logs, update downloads, caches, and downloaded
tools. It removes MTUI's launchers and its managed shell PATH blocks,
while preserving other shell settings and other applications' data. Custom XDG
directories recorded at installation and the current/default XDG locations are
included. Independently installed system tools and shared system libraries are
managed by their package manager. User/archive/source installations use the same
offline command on every distribution. Native packages are removed through APT,
DNF, pacman, Zypper, RPM, or APK as applicable, and may need `sudo`.

**Linux (Debian/Ubuntu package, x64)** — download `MTUI-<version>-linux-x64.deb` from the
[latest release](https://github.com/lightzgls/mtui/releases/latest), replace
`<version>` with the downloaded version, and run:

```sh
sudo apt install ./MTUI-<version>-linux-x64.deb
mtui
```

APT installs any missing runtime libraries, including WebKitGTK for sign-in.
The package also adds a terminal launcher to your desktop's application menu.
Upgrade by installing the newer `.deb` the same way, then restart MTUI.
The v0.13.2 package has Debian version `0.13.2-1`, which upgrades earlier
MTUI packages.
Run `mtui-uninstall` to remove the package and all local MTUI data. Using
`sudo apt remove mtui` alone removes the package while leaving user data.
Root-owned packages are updated with APT rather than the in-app updater.

Linux packages are available from v0.11.3. Earlier releases only have Windows
downloads; building from source remains available below. The binaries are built
on Ubuntu 22.04; older distributions may not provide compatible runtime libraries.

**Linux archive (x64)** — download `MTUI-<version>-linux-x64.tar.gz`, then extract
and install both executables together:

```sh
tar -xzf MTUI-<version>-linux-x64.tar.gz
bash MTUI-<version>-linux-x64/install.sh --bundle MTUI-<version>-linux-x64
mtui
```

The bundled installer registers both `mtui` and `mtui-uninstall` and configures
terminal PATH. Open a new terminal after installation. Add `--skip-deps` when
the runtime libraries are already installed; installation from the extracted
bundle then needs no download. Missing libraries can be installed automatically
on supported distribution families; other distributions must provide ALSA,
OpenSSL 3, GTK 3, WebKitGTK 4.1, and D-Bus. The uninstall command is independent
of the distribution. Verify `SHA256SUMS` before extracting an archive.

Each release includes `SHA256SUMS`. To check a downloaded package or archive,
put it beside that file and run `sha256sum --check --ignore-missing SHA256SUMS`.

### Building From Source

**Linux and macOS** — install Rust first. Linux also needs development libraries.

Debian or Ubuntu:

```sh
sudo apt install build-essential pkg-config libssl-dev libasound2-dev libdbus-1-dev libwebkit2gtk-4.1-dev
```

Fedora:

```sh
sudo dnf install gcc pkgconf-pkg-config openssl-devel alsa-lib-devel webkit2gtk4.1-devel
```

Arch Linux:

```sh
sudo pacman -Syu --needed base-devel pkgconf openssl alsa-lib webkit2gtk-4.1
```

Clone the repository, then build and install MTUI:

```sh
git clone https://github.com/lightzgls/mtui.git
cd mtui
cargo build --release --locked --bins
# Linux:
bash scripts/install-linux.sh --build-dir target/release --skip-deps
mtui
```

On Linux, the source installer registers `mtui` and `mtui-uninstall` together
and configures terminal PATH for both. Open a new terminal after installation.
Local builds are checked for runtime compatibility without imposing the prebuilt
archive's x86-64/glibc restriction, so the same commands work on every Linux
distribution where the source build runs. Both the player and sign-in helper are
installed together. macOS users can use
`cargo install --path . --bins --root ~/.local --locked --force` and add
`~/.local/bin` to PATH.

Linux maintainers can produce the `.deb` and `.tar.gz` packages with
`cargo build --release --locked --bins`, then
`bash scripts/package-linux.sh <version>`. Packaging also needs `dpkg-dev`.
The output, including the release's `install.sh`, is written to `target/packages/`.
Official releases build on Ubuntu 22.04, scan both binaries for native dependencies,
and test the packages on four distribution families before publishing. See the
[release guide](releasing.md) for the complete build and verification process.

### No Additional Downloads

Playing and saving music, including as MP3 or FLAC, need nothing besides MTUI.
The Ubuntu desktop image already includes the needed native libraries; other
distributions or minimal installations may need additional system packages, which
the package manager lists before installation.

Versions up to 0.12.1 downloaded yt-dlp, Deno, a PO-token provider and FFmpeg.
MTUI no longer uses them.

## Usage

The top bar provides Back, Home, Library, Playing, search, and Menu. Back and
`Alt-Left` follow the same history as `Esc`. Search supports cursor movement with
Left/Right and Home/End, Delete, `Ctrl-W` to delete the previous word, and
`Ctrl-U` to clear the query. The current page remains visible while typing;
Esc cancels and restores it. Home opens with large cover
cards from Listen again (or the first available collection), followed by compact
Quick picks. Shelf headings, artwork, and song grids keep clear spacing, and
short windows adapt to smaller complete cards. Navigation and footer controls
have side margins, with a blank row below the footer actions.

Open **Library** in the top bar, App Menu, or with `L`. Sign in with `M` to
access **All, Playlists, Songs, Albums, Artists, and Subscriptions**. **Offline** (`7`) works without signing in. `1`–`7`
or `Tab` switches categories; narrow windows show the current category with
previous/next buttons. **Liked Music** (`f`) opens your liked-song playlist.
Songs show title, artist, album, and duration; other collections use compact
artwork cards. Artists open the music saved from that artist, while Subscriptions
open followed artists' full pages. There is no additional Library search box.

Library remembers each category's selection and position, including after
opening a collection or returning from playback. Use the arrows, `hjkl`, or
page buttons to browse; **More** loads another page when available. `o` cycles
the sort orders supplied by YouTube Music, and `r` refreshes the collection.
Loading failures preserve previously loaded items and offer a retry. The account
name and playback controls remain visible while browsing.

While a track is loaded, Home, Search, Library, and Artist keep a Now Playing
column in a thin frame on the right, with the artwork, track information, and
Queue / Lyrics / Related / Comments tabs. Pausing keeps the column visible;
Stop removes it and returns its width to the page. Click **Open player** to open
Now Playing; Esc returns to the previous page. Sidebar clicks and scrolling
leave the browsing page and any unfinished search in place.
Starting a song while browsing updates the sidebar. Open the expanded player
with **Open player** or `P` to keep the larger view while changing tracks.

Now Playing places the cover on the left and Queue / Related / Comments above
Lyrics on the right. Each region scrolls independently; lyrics remain visible
while browsing the other panels. Short windows compact these regions, and
narrow windows move the track header above them. Progress and playback controls
stay at the bottom on every page. The cover supplies a muted solid background,
matching surfaces, and an accent throughout the app.

To resize the sections, drag the lines between them. A line lights up when you
point at it, and shows which way it moves. The left edge of the sidebar changes
its width, and the line below its tabs resizes the artwork. In Now Playing, drag
the line left of the panels or the one below **Lyrics**. MTUI remembers these
sizes and limits dragging when the terminal is too small. To restore the
original sizes, open **Settings → Appearance → Panel sizes** and press Enter.

**Colors.** The interface takes its color from the current cover. To keep one
color instead, open **Settings → Appearance → Colors** and choose Mint, Blue,
Amber or Neutral. Text stays readable whatever the cover looks like: MTUI
lightens a word that would be too close to the color behind it. **High
contrast** goes further, with a black background and brighter text.
Artwork itself never changes.

**In lists,** the selected row has a gray background and a colored edge. The
song that is playing has the Playing symbol and a colored title, so you can tell
the two apart. Cards for that song say **Playing**. Under each card is what it
is, such as **Song**, **Video** or **Album**, and its length when YouTube Music
sends one. Search results show the length on the right in the same way.

The active page and panel are highlighted. Normal playback gives about 60% of
the content width to the artwork, with the track title and artist directly below
it. Playing shows the song identity below its cover; other pages keep it in
the sidebar. Playback buttons stay centered, including on Home.

Navigation symbols need no font installation. In the native Windows console,
MTUI checks the current font and uses supported Unicode symbols, with simpler
alternatives where available. Missing symbols retain the text label. Terminals
whose visible font cannot be inspected use text labels for compatibility.
The player and queue share the supported Playing symbol, with an ASCII `>`
fallback when the font is unknown.

MTUI uses the mint strip icon for the app, installer, and Windows tray. The tray
strips rise while playing and smoothly settle into a flat silver strip when
paused or stopped. The icon is fixed; older icon preferences are ignored while
other settings are preserved.

On Lyrics, click **Expand** or press `e` for a full-width reading view; `e` or
Esc restores the artwork. Click **Follow lyrics** or press `f` to resume synced
lyrics after scrolling, or pause following to read ahead. Expanded lyrics use
more space and centered lines; the terminal still controls the actual font size.

If a lookup returns plain lyrics or fails, MTUI retries twice while Lyrics is
open, after 2 and 8 seconds. Existing words stay visible and switch to synced
lyrics as soon as timings arrive; restarting the song is unnecessary. Successful
timings for up to 16 recently viewed songs are kept in memory for the current
session (up to 32 KiB of lyric text per song). Plain lyrics and failures are not
cached. The panel labels untimed results **Unsynced lyrics**. Timings still
depend on what YouTube Music or LRCLIB publishes for that recording.

Queue entries use one row per song with clear title, artist, and duration
columns. Click a song title to select it, then right-click or press `.` for
**Move up**, **Move down**, or **Remove from queue**. Double-click the title, click the play
marker, or press Enter to play the song. The current song and past songs cannot be removed.
Drag an upcoming song by its title onto another upcoming row to change its
position, or select it and press `Alt-Up` / `Alt-Down` (`Shift-Up` / `Shift-Down`
and `K` / `J` also work). The selected song moves visibly; the queue scrolls
only when selection reaches an edge. A drag never starts playback or seeks.
Action feedback remains visible beneath the transport during playback.
The queue heading shows the source name; editing actions stay in the song menu.
Short windows use compact rows. Click the current artist or album to
open its page when YouTube Music provides that link; queue artists are clickable
when the artist column is visible.
Playlist and Library song rows, Library cards, and Related recommendations also
link the artist name when its full name is visible and YouTube supplies an artist
route. These names have a subtle underline. Clicking one opens Artist; Back
returns to the selected item and scroll position. Right-click still opens the
item's action menu.

Routine page totals and repeated “playing” song details no longer occupy the
status line. The player keeps one song caption, while errors and action feedback
remain visible. Paused and loading states still appear beside the song.

Artist top songs and catalogue cards are clickable, with previous/next buttons
to reach items beyond the visible section. **Show more** (`e`) fetches the
artist's full Top songs listing when YouTube supplies its route, and expands
the section; **Show less** collapses it again. **Play all** (`a`) loads that same
listing and plays it in provider order, including songs beyond the preview.
This queue ends after its last song. Back restores the artist and loaded list.
Long albums, playlists, podcasts, and artist song lists open with their first
songs and load more as you scroll. Lists show 200 songs per page. Use the arrows
beside the title or Page Up and Page Down to switch pages; `1/2+` means there are
more to load. End goes to the last song, loading the rest on the way. Play,
Shuffle and Download still cover the whole list: a playing list fetches its next
songs by itself, and Shuffle starts at once and mixes in the rest as it arrives.
If loading is interrupted, press `r` to continue. A failed expansion
keeps the original preview and offers **Retry more**.
Related uses cover thumbnails with
titles and details underneath its section headings. Right-click selects the item
before opening its actions.

Right-click a song, or select it and press `.`, to use **Play next** or **Add to
queue** on Home, Search, Artist, Library, and Related. These actions become
available once the current playback queue has loaded. Play next inserts the
song immediately after the current track, or promotes it there if already
upcoming. Add to queue appends it once. Both keep the current song playing.

The volume −/+ buttons, keyboard `-`/`+`, and mouse wheel over the volume control
change the level in 5% steps. Clicking or dragging its bar snaps to a 5% value.
Volume is capped at 100%. Click **vol** to mute and restore the previous level.
Click the current song's cover artwork to pause or resume playback.

Live streams play like songs and show **LIVE** and how long you have listened
instead of a progress bar. They start about 30 seconds behind the broadcast and
have no position to skip to. They cannot be saved for Offline. Search marks them
**LIVE**; to find more of them, press `6` for **Videos**.

Search under **All** also finds podcasts, their episodes, audiobooks, and
profiles, and names each kind. Open a podcast to list its episodes and play one
like a song. Episodes can be saved one at a time.
Podcasts saved in your YouTube Music library are not shown.

Enable **Settings → Playback → Precision volume** to adjust volume by 1% per
wheel step over the current song's cover art. Scroll up to increase and down
to decrease. The preference is saved across restarts; other volume controls
continue to use 5% steps.

The playback bar offers **Like, Share, Save to playlist, Shuffle, Repeat, and
Output**. Smaller windows keep the full set in **Actions**, also available with
`Ctrl-P` outside search entry. Share shows the song's YouTube Music link; the
Windows build also provides a Copy link button.
**System default** follows output changes, including unplugging headphones,
and reconnects at the current song position while retaining pause and volume.
Like and playlist saves use the signed-in account and show pending, confirmed,
or failed states. The playlist picker marks songs already saved and keeps the
song it was opened for even if playback moves to another track.

To create a private YouTube Music playlist, choose **New playlist** in Library
or press `N`. Choose **New playlist** in **Save to playlist** to include the
current song when creating it. Open a playlist you own and use **Edit** or
press `.` to rename it, remove the selected song, or move that song up or down.

`Ctrl-K` shows a compact menu grouped into navigation, app preferences, and
window actions. Its displayed shortcuts work while the menu is open. Settings
groups audio output and precision volume under Playback, cover choices under Appearance,
and Discord/tray switches under Integrations. Click a value or press Enter to
choose it; a choice list changes nothing until you confirm. Esc cancels the
choice list, then returns to Settings and the menu it was opened from.

**Settings → Appearance → Show key hints** shows or hides the subtle shortcuts
beside buttons, category tabs, menu actions, and the footer guide. It is on by
default and saved across launches. Labels stay readable in smaller windows by
dropping a whole hint before shortening a button; the keyboard reference in
Help remains available when hints are hidden. Hidden hints do not disable keys.
`Ctrl-L` likes the current song, `Ctrl-Y` opens Share, `Ctrl-A` saves it to a
playlist, and `Ctrl-O` opens audio-output choices outside text entry and dialogs.
Album and playlist pages use `a` for Play all, `z` for Shuffle, and `r` to reload.

Albums play and download the album's own recordings, even where YouTube Music
also has a music video of a song, which can be longer or shorter.

`Ctrl-K` opens the global App Menu. Outside search entry, `.` opens actions for
the current page or selection. The terminal UI also accepts the mouse: use the
wheel to navigate and click the search box to edit. Across Home, album/playlist
lists, Artist, Library, Related, and Queue, click a song once to select it;
double-click or press Enter to play it. Right-click selects it and opens its
menu. Album and artist links, player tabs, and explicit playback buttons open
or act on one click. Home sections also have clickable
`<` / `>` buttons beside their headings to browse beyond the visible songs;
they dim at the beginning or end. Song artwork and captions share the same
selection and double-click behavior. Click or drag the progress bar to
seek; the persistent player also exposes previous, play/pause, next, and volume
controls wherever the terminal is wide enough to show them clearly. Press `m`
or click the `vol`/`mut` label to mute or restore the previous volume. Right-click
an item to select it and open its actions; every menu row is clickable. If a
track cannot play, press `r` to retry it or `n` to skip to the next queue item.

### First Run

| Experience | Account needed | How to connect |
|---|---:|---|
| Search and playback | No | Start typing with `/` or `i` |
| Personalized Home and saved playlists | Yes | Press `M` or use App Menu → Account & Sessions |
| Likes, saving songs to playlists, and listening-history sync | Yes | Use the same YouTube Music session |
| Share links, shuffle, repeat, and output-device selection | No | Use the playback bar or `Ctrl-P` |

### Sign In

Press `M`. MTUI opens Google's sign-in form in a temporary native window.
Complete Google's flow and the window closes as soon as the session is ready.
MTUI stores the resulting YouTube session cookies in its private configuration
directory; it does not receive the password entered into the page.

MTUI sends the session only to YouTube itself, for your library, Home, radio and
history, and to play age-restricted songs. MTUI is unofficial, and
you use it at your own responsibility.

**Age-restricted songs.** YouTube gives these only to signed-in accounts. Once
you are signed in, MTUI asks for such a song with your account, but only after
YouTube has refused it without one. Turn off **Settings → Playback → Play
age-restricted songs** to prevent that. Other songs, songs prepared ahead, and
downloads never use the account, so age-restricted songs cannot be saved. They
only come together with a small picture that MTUI discards, so they use more
data: about 18 MB for four minutes.
Songs for YouTube Premium members do not play.

Radio queues use this saved session so YouTube Music can personalize the tracks
it recommends. Initial queues, additional pages, and fallback stations all use
the current session. Without a saved session, radio remains available anonymously.

On Linux and macOS, the WebKit sign-in code lives in the small `mtui-sign-in`
companion installed automatically with MTUI. It runs only during sign-in and
exits immediately afterward, keeping the long-running player free of the browser
runtime. Windows keeps the same behavior inside its single published executable.

**Staying signed in.** YouTube regularly replaces parts of a sign-in. While MTUI
is open, it asks YouTube for the new parts with one small request every ten
minutes, as an open YouTube tab does, and again when it starts. If YouTube turns
down a request in between, MTUI renews the sign-in and repeats the request.
No browser is involved, because one takes far more memory than MTUI.

A sign-in that was not renewed for about two hours, because MTUI was closed or
the computer was asleep, needs more than that. As soon as YouTube turns it down,
MTUI runs the sign-in window out of sight. Google still recognizes the window's
own profile, so MTUI gets a new session for the same account and repeats the
request. In a test this took about 5 seconds and 90 MB. Music keeps playing
meanwhile. This never happens while the normal renewal works, and MTUI does not
repeat it if it did not help.

Only when Google wants you to sign in again, for example after you change your
password or sign out everywhere, does MTUI say once that the sign-in has expired.
**Menu → Account** then offers to sign in again, or press `M`. Until then MTUI
works as if signed out. The window keeps its own private profile, so if Google
still recognizes it, it closes by itself within seconds. Signing in again to the
same account does not interrupt the music. Without a connection, MTUI waits and
does not call the sign-in expired.

A complete `Cookie` request-header value may still be placed manually in
`cookies.txt` as a compatibility fallback. Treat that file like a password. MTUI
does not renew it, because it belongs to the browser it came from.

To log out, open **App Menu → Account & Sessions → Log out of YouTube Music**.
MTUI removes its saved session, the manual-cookie fallback, and its private
sign-in profile without stopping current playback.

### Controls

Windows publishes an MTUI media session to the system media panel, including
title, artist, playback state, position, and duration. Play/pause, next/previous,
and seeking use the same player as the terminal and continue to work in tray mode.
The session belongs to a persistent MTUI window with application identity
`io.github.lightzgls.MTUI`, so closing or reopening the console keeps it alive.

Linux exposes `org.mpris.MediaPlayer2.mtui` on the desktop session D-Bus.
Desktop media widgets and media keys can discover MTUI, read the track and
timeline, and control play/pause, next/previous, seeking, and volume. A second
instance gets a separate MPRIS name. A desktop session bus is needed; playback
still works in environments without one. For example, with `playerctl` installed:

```sh
playerctl --player=mtui metadata
playerctl --player=mtui play-pause
playerctl --player=mtui position 60
```

| Key | Action |
|---|---|
| `Ctrl-K` | Open the App Menu for navigation, accounts, settings, help, quit, and Windows-only tray actions |
| `.` | Open page and selection actions, including available artist links |
| `Ctrl-P` | Open all six playback actions outside search entry |
| `?` | Open keyboard help |
| Arrows or `hjkl` | Move through rows, cards, shelves, and tabs |
| `g` / `G` | Jump to the beginning or end |
| `Page Up` / `Page Down` | Move by a page |
| `Enter` | Play or open the selected item |
| `/` or `i` | Search |
| `Esc` or `H` | Back or Home |
| `P` | Open the player |
| `Space` | Pause or resume |
| `+` / `-` | Change volume |
| `m` | Mute or restore the previous volume |
| Left / Right | Seek five seconds while browsing tracks or the player |
| `n` / `p` | Next or previous track on the player |
| `r` | Retry the current track on the player, or refresh the current browse page |
| `R` | Cycle repeat off, all, or one |
| `d` | Remove the selected upcoming queue track |
| `K` / `J` | Move the selected upcoming queue track |
| `z` / `C` | Shuffle or clear upcoming tracks |
| `1`-`4` or `Tab` | Open Queue, Lyrics, Related, or Comments |
| `e` on Lyrics | Expand or restore the lyrics reading view |
| `f` on Lyrics | Pause or resume following synced lyrics |
| `c` | Change cover-art size |
| `M` | Import or refresh the personalized Home session |
| `D` | Toggle Discord Rich Presence directly |
| `S` or `Ctrl-S` | Open grouped settings; Enter chooses a value, Left/Right cycles choices |
| `B` | Continue in the Windows notification area |
| `q` or `Ctrl-C` | Quit |

### Settings Support

Settings show platform labels for restricted features in wide terminals and in
the selected setting's detail in narrower terminals. Unavailable controls are disabled.

| Setting | Windows | Linux |
|---|---|---|
| Audio output | Yes | Yes |
| Precision volume | Yes | Yes |
| Colors | Yes | Yes |
| Cover style | Yes | Yes |
| Panel sizes | Yes | Yes |
| Play age-restricted songs | Yes, signed in | Yes, signed in |
| Discord presence | Yes, Discord must be running | Yes, Discord must be running |
| Keep tray icon visible | Yes | No |
| Click tray icon to pause / resume | Yes | No |
| Download folder | Yes | Yes |
| Automatic updates | Yes | Yes, writable installation |
| Updates | Yes | Yes, writable installation |

Playback, appearance, the download folder, and Discord are also available on macOS.
In-app updates are currently Windows/Linux only; macOS updates manually.

### Windows Tray

Press `B` while music is playing to close the terminal and continue in the
notification area. Closing the terminal with its `X` button also moves MTUI to the
tray without interrupting playback. The tray menu can show MTUI, pause or resume,
move between tracks, and quit.

Opening the executable or its shortcut again restores the running session.
Use **App Menu → Quit**, the tray's Quit command, or `Ctrl-C` to exit fully
before opening an updated build.

Enable **Keep tray icon visible** under Settings → Integrations to retain the icon while the
terminal UI is open. Windows may place new icons under the hidden-icons `^` menu.

The mint strip icon uses four slim strips. They settle into a flat silver strip
when playback is paused, stopped, or loading, and rise again when playing. The
transition takes 280 ms, then stays still. The icon follows playback whether
MTUI is in the terminal or running in the background.

Enable **Click tray icon to pause / resume** in the same section to make a left-click
pause the music and a second click resume the same song at the same position.
The current song and queue are kept. This setting is off by default, so a click
normally opens MTUI. With it enabled, use **right-click → Show the player** to
open the terminal. The preference is saved across restarts; existing installations
with the former click-to-stop preference enabled keep these controls enabled.

### Configuration

| Platform | Configuration directory |
|---|---|
| Windows | `%APPDATA%\mtui` |
| Linux / macOS | `$XDG_CONFIG_HOME/mtui`, or `~/.config/mtui` |

MTUI keeps the last Home feed there as `home.json` and shows it at startup while a
fresh one loads. It is shown only to the account it belongs to, and logging out
deletes it.

Relative XDG configuration paths are ignored in favor of the default. Program
files and this directory are separate; reinstalling the app does not require
signing in again. Tools that versions up to 0.12.1 downloaded are no longer used
and can be deleted after updating. They are in `%LOCALAPPDATA%\mtui\bin` on Windows or
`$XDG_CACHE_HOME/mtui/bin` (default `~/.cache/mtui/bin`) on Linux/macOS.
YouTube's player script, which only
age-restricted songs need, is kept in the configuration directory as
`player-script.js` for three days.

**Resource use.** MTUI finds, streams and decodes songs itself; playing music
never starts another program. A song arrives in segments of five to seven
seconds. Six are held at most, about half a megabyte, beside 24 reusable
1,024-frame blocks of decoded audio (192 KiB for stereo). A stream change may
briefly overlap two streams. In the last 45 seconds of a song, MTUI looks up the
next one and fetches its first few seconds so that it follows without a pause. MTUI holds
one current cover, and its Home/artist artwork LRU is capped at 32 images with a
raw RGB budget of about 6 MiB. Late image replies for evicted cards are
discarded. Caches do not grow with the number of songs played.

Saving a song uses the same stream, and MTUI converts it to MP3 or FLAC itself,
piece by piece. No other program is started for either. Signing in opens a
browser window, which takes far more memory than MTUI until it closes: around
150 MB in total on Windows. That happens only when you ask for it. MTUI keeps it small by
opening Google's form directly, without YouTube Music around it. The full site
opens only if YouTube does not accept the session, so that it can show why.
`scripts/measure-memory.py` records the highest memory use of MTUI and everything
it starts; see [Testing MTUI](testing.md#measuring-memory).

**Playback recovery.** A song's links expire after a few hours, for example
during a long pause. MTUI then asks for new ones and continues at the same
segment while the buffered audio plays on. If that fails, it reopens the song at
the current position, at most three times, before showing an error. Automatic
recovery and manual Retry both bypass failed cached links.

**Cover art.** The player and Discord prefer the track's square YouTube Music
artwork. After the Music lookup finishes, Discord uses the YouTube video
thumbnail if no Music artwork is available. The player also falls back to the
video thumbnail if Music artwork cannot be downloaded or decoded.

**Artwork display.** Covers are center-cropped to a square and drawn as colored
text, two pixels to a character, so they look the same in every terminal and
keep scrolling and resizing fast. **Cover style** in Settings switches the large
current-song cover between this and colored ASCII. Kitty and Sixel images were
removed because sending them made scrolling slow; a saved choice for them is
ignored. MTUI's native Windows window locks font zoom and recalculates artwork
geometry when resized or moved between monitors with different scaling.

On Windows, MTUI opens its native console helper by default, as in v0.11.7,
without launching PowerShell. Choose **Settings → App → Open MTUI with** to
choose Native console or an installed Windows Terminal, Alacritty, or WezTerm.
MTUI checks common install folders and PATH when you open the picker. The choice
applies the next time the player window opens. The audio player stays separate, so closing the
terminal can still move playback to the tray. Set
`MTUI_TERMINAL=windows-terminal` to opt into the Windows Terminal launcher when
`wt.exe` is installed. If it is unavailable or fails to start, MTUI falls back
to the native console. The size of a character reported by the terminal keeps covers square.

To diagnose graphics without signing in, playing audio, or replacing a running
player, run `mtui.exe --diagnose-graphics | Out-String` in PowerShell. A temporary
terminal opens, queries the size of a character, prints a JSON report, and
closes. The normal application log also records it each time its foreground
window opens.

**Diagnostics.** MTUI records startup, shutdown, crashes, and subsystem failures
in `mtui.log` inside the configuration directory. The log rotates at 1 MiB and
keeps one backup as `mtui.log.1`. URLs and credential-bearing messages are
redacted; cookies, tokens, and song titles are not intentionally logged.
Use **Menu → Copy diagnostics** to share the MTUI version, the platform and the
latest playback error of this run.
The report contains no raw log lines, account data, or listening history. If
your terminal blocks clipboard access, the report is also shown on screen.

**Downloads and offline music.** Click Download next to Save or press `Ctrl+D`
for the playing track. For another song, select it and choose **Download
selected song** from the `.` menu. Use **Download** in an album or playlist
header to save the entire collection. Only download music you have permission
to save. MTUI downloads two songs at once, skipping duplicate
IDs and existing downloads. Keep the app open while songs download. **Cancel pending downloads**
in the menu lets the current songs finish.

The header shows progress for the whole session. Click it, or choose **Manage
downloads** in the menu, to manage the queue. Pick a song with the arrow keys,
the wheel or a click, then press `x` to remove it (or skip it while it is
downloading), `t` to download it next, Alt+Up/Down to reorder it, or Enter to
retry it after a failure. `p` pauses after the current songs, `s` stops
everything, `c` cancels pending songs, `r` retries all failures and `n`
switches between one, two and three songs at once. More at once is faster but
makes YouTube more likely to refuse downloads. The time left appears after the
first song.

When YouTube refuses downloads, MTUI keeps the songs in the queue, waits 1, 5,
15 and then 30 minutes between tries, and continues one song at a time. Press
`p` to try at once. A song refused three times on its own is marked as failed.

Downloads never use your YouTube account, even when you are signed in. Reading
the song list of a playlist does, because it may be private. To stay under
YouTube's limits, the first 50 songs download at full speed and the rest are
spaced out to about 200 an hour.

MTUI estimates the size of a queue before downloading it. If it would leave
less than 500 MB free, downloads stay paused until you press `p`. They also
pause if the drive fills up later.

Closing MTUI keeps the waiting and failed songs in `download-queue.json` in the
configuration directory. The next start shows them as paused. Choose **Resume
downloads** in the menu, or press `p` in the Downloads panel, to continue. A
song interrupted by closing starts again from the beginning. When MTUI starts, it
removes unfinished `.mtui-` folders from the download folder if they have not
changed for an hour and hold only its own download files.

Choose M4A (original AAC), MP3 (320 kbps) or FLAC. Conversion from AAC to
FLAC cannot restore lost audio detail.

Each song is a single file with title, artist, album, cover and lyrics when available.
Timed lyrics use LRC timestamps inside the lyrics tag. MP3 also includes
an ID3 SYLT frame. Other players vary in their support for embedded timing.

Open **Library → Offline**, **Menu → Offline music** or run `mtui --local` to start on the local
list. Background networking can still occur. Put MP3, FLAC, PCM WAV or AAC
M4A files directly in `~/Music/MTUI` (Windows `%USERPROFILE%\Music\MTUI`).
Open **Settings → App → Download folder**. On Windows and Linux desktops,
click **Browse** or press **Ctrl+B** to pick a folder. Canceling the picker
keeps your draft. You can also type an absolute path or a path starting
with `~/`. Press Enter or click **Save** to apply the change.
MTUI creates the folder if needed and rescans it immediately. Existing files
stay in their original folder. Press Esc to cancel, or Ctrl+U then Enter to
restore the automatic location.

On Linux, the automatic location is the `MTUI` subfolder of your XDG music directory for
downloads and offline playback. It checks an absolute `XDG_MUSIC_DIR`
environment variable first, then `user-dirs.dirs` in `$XDG_CONFIG_HOME`
(normally `~/.config`), and falls back to `~/Music/MTUI`.
Set `MTUI_MUSIC_DIR` before launch to override the entire path on any platform.
Unset this variable and restart MTUI to edit the folder in Settings.
Press `r` to rescan.
Subfolders are skipped. Keep the video ID in MTUI filenames so the app can
match offline plays to online history and use local audio when available.
Personal files use the `Artist - Title` naming convention. Local plays stay
out of YouTube history and Discord presence.

Offline music shows storage usage. Click **Downloaded** on the player or
open a downloaded song's menu to manage its file and **Remove download**.
MTUI keeps verification records in its configuration directory. Only files
matching a download record can be removed from the app.

Press `o` in Offline, or click **Sort**, to order songs by title, artist, album
or newest. MTUI remembers the choice. Sorting by album lists the albums: click
one or press Enter to open it, then Enter to play from the selected song.
**Play album** plays all of it, and Esc or **All albums** returns to the list.
Songs in an album appear in the order they were added to the folder, because
the files have no track numbers. Albums that share a title are shown as one.
Files you add yourself appear under **No album**.

**Listening history.** Open **Library → History** or **Menu → Listening history** to see recorded
plays grouped by local calendar day, newest first. Each row shows the cover
when available, song, artist, time and listening duration. Click anywhere on
the row or press Enter to play it in Now Playing. Back restores your position. In either list, press `f` to filter by song, artist or album,
then Enter to keep the filter or Esc to cancel. Esc clears an applied filter.
History totals follow the filter. This list reads MTUI's local
journal and is available without signing in. Press `r` to refresh it.

With YouTube Music signed in, MTUI reports a song after
30 seconds of actual playback. The local journal records the full listening
duration when you skip, finish, or quit. Pauses, buffering, and seek jumps do not
count as listening. Reports are persisted before network delivery, retried every 30
seconds while open and on the next launch, and acknowledged only after the song
appears in recent YouTube Music history. A successful telemetry HTTP response
alone does not discard the pending report. YouTube account history must be
enabled for writes to appear. Pending reports are only delivered under the
credentials present when the track started. A credential change or upgrade
from a version without that binding retires older pending reports. The local
listening journal is retained. Signing in again to
the same account keeps the current song and queue playing while refreshing account
data. Logout and account changes clear the current
playback and browsing view so the next session cannot see the previous account's
tracks.

## Installation and Update Troubleshooting

| Problem | Next step |
|---|---|
| `curl` is missing | Install curl and CA certificates through your distribution's package manager, then retry. |
| No interactive terminal during dependency installation | Run from a terminal, or inspect the script and use `bash install.sh --yes` to accept the transaction explicitly. On Arch this also accepts proposed system updates. |
| Existing `~/.local/bin/mtui` belongs to another installation | Close MTUI and move the old player and helper aside, then rerun the installer. Do not delete the configuration/cache directories. |
| Missing libraries on an unrecognized distribution | Provide ALSA, OpenSSL 3, GTK 3, and WebKitGTK 4.1 runtimes with your package manager, then retry. |
| ARM, Alpine/musl, or glibc older than 2.34 | The published x64/glibc binaries cannot run here. Use a source build with compatible dependencies; a separate prebuilt target is not currently published. |
| Immutable Linux desktop | If runtimes are already available, a writable per-user installation can work. Otherwise provide the runtimes or install inside Distrobox; the installer does not alter the immutable base. |
| In-app update reports a read-only installation | Use the package manager for a system-owned installation, or migrate once to the per-user curl installation. Do not launch the player with sudo. |
| Checksum or compatibility check fails | Do not bypass verification. Retry the download; rerun the installer if additional runtime libraries are required. Keep the existing binaries together. |
| Sign-in cannot open | Use a graphical desktop with a working display session. Linux needs the companion next to the player and WebKitGTK 4.1; Windows needs WebView2. |

For bug reports, include the app version, distribution/version, architecture,
terminal, installation method, and error text. Do not attach cookies, session
files, or private browser profiles. See the [testing guide](testing.md).
