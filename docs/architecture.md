# MTUI Architecture and Code Organization

MTUI is organized by feature and execution boundary: the terminal UI, application orchestration, audio, and background work. A module can contain multiple files; there is no need to introduce another crate just to split a long file.

## Assessment of the Current Code

Several solid foundations are already in place:

- `ui` handles rendering with Ratatui; `app` handles actions and state. Audio belongs to `player`, while HTTP and subprocess work belong to workers in `source`.
- `Request`, `Response`, `Command`, and `PlayerEvent` represent communication between components through messages. Request IDs, queue epochs, and session generations handle late responses instead of assuming that operations finish in order.
- The queue, navigation history, and caches are bounded. These limits must be preserved when refactoring an application that prioritizes low memory usage.
- Scenario tests use inert player/source services to control events. Each orchestration test does not need to open an audio device or access an account.
- `mtui-resolver` already provides a separate crate boundary for stream resolution.

Before this reorganization, `app.rs` contained approximately 7,200 lines and `ui.rs` nearly 7,000 lines, including tests. They combined many reasons for change in the same file: changes to menus, seeking, sign-in, navigation, or lyric rendering all touched a central file. Splitting the code into modules makes the relevant parts easier to find and modify, but does not yet divide `App` into fully independent state components.

## Structure

```text
src/
  main.rs                  Startup and foreground/background loops
  app/
    mod.rs                 App, service initialization, overlays, and shared APIs
    account.rs             Sign-in, expiry, and sign-out state and handling
    artwork.rs             Artwork state, caching, and terminal image placement plans
    browse/                Home, Library, artists, search, navigation, and track selection
    controls/              Input, menus, settings, and track actions
    desktop.rs             Tray, media controls, and Discord activity
    playback/              Current track, queue, play/seek/stop, and recovery
      state.rs             Playback state, pending seeks, and listening
    responses.rs           Polling and applying responses from source workers
    testing/               Unit tests, scenarios with fake services, and performance probes
  ui/
    mod.rs                 Frame composition and image plans
    pages/                 Home, Search, Library, artist, album, and playlist pages
    player/                Now Playing, sidebar, queue, lyrics, comments, and related tracks
    modals/                Menus, settings, sign-in, notifications, and track dialogs
    artwork.rs             Image fitting, cropping, and pixel/ASCII rendering
    cards.rs               Shared cards and shelf geometry
    mouse.rs               Hit testing and positioning for continuous controls
    paging.rs              Pagination controls
    palette.rs             Artwork-derived colors and readable text colors
    shell.rs               Header, content area, and shared geometry
    split.rs               Sizes of regions that can be resized by dragging
    status.rs              Footer, mini player, transport, and volume
    text.rs                Terminal text measurement, truncation, wrapping, and marquees
    tests.rs               Layout/render tests with TestBackend
  player/                  Audio thread, decoder, output, and HTTP streaming
  source/
    mod.rs                 Track, BrowseEndpoint, and ArtistRef types
    catalog/               Home, artists, albums, playlists, Library, and search
    http/                  HTTP client, response body limits, and test fixtures
    listening/             Listening progress tracking, journal, and history submission
    worker/                Background work coordination and request queues
    youtube/               Innertube, sign-in sessions, and now-playing data
    cover.rs               Cover image downloading and decoding
    errors.rs              Provider error messages
    lrclib.rs              Lyric lookup through LRCLIB
  session/                 Saved sessions, their renewal, and the sign-in webview
  desktop/                 Media controls, tray, Discord, and clipboard
  runtime/                 Configuration, diagnostics, process locking, and updates
  terminal/                Console, input, frame pacing, and terminal graphics support
    graphics/              Terminal capability detection, image caching, Kitty, and Sixel
  bin/mtui-sign-in.rs       Standalone sign-in executable
crates/mtui-resolver/       Stream URL resolution and validation
```

`main.rs` is the only file directly under `src/`. Each group places its module entry point in `mod.rs`, alongside the group's implementation files.

## Code Placement Rules

1. Place **behavior** under `app/` and **rendering** under `ui/`, in the corresponding feature groups. Matching filenames make both sides of a flow easier to find, for example `app/browse/library.rs` and `ui/pages/library.rs`.

2. Shared formatting, text measurement, and geometry functions belong in specifically named modules such as `ui/text.rs`, `ui/cards.rs`, and `ui/artwork.rs`. Avoid collecting everything in `utils.rs`, `helpers.rs`, or a `common` directory with no clear owner.

3. `app` dispatches background work; provider parsers and HTTP code do not belong in `ui`. Workers return data rather than directly controlling the interface.

4. Import explicitly from the owning module. Use `pub(super)` for implementation details that need to be shared with the parent module, and restrict visibility to the subsystem for details shared between groups, for example `pub(in crate::app)`. In `app/mod.rs` and `ui/mod.rs`, re-export only names needed elsewhere or already used as part of the internal API. Do not use `include!` to split files.

5. Keep tests close to the feature or in a separate test file within the module. Keep scenarios that span multiple features in `app/testing/scenarios.rs`. Update the runner's filters when test module paths change.

6. Create a separate crate when there is a genuinely independent API and dependency set, a need for reuse, or a build boundary. Line count alone is not a sufficient reason.

## SOLID in Rust

SOLID can be applied as a set of design principles. Rust expresses them through modules, composition, traits, and behavioral contracts; there is no need to build a class hierarchy.

| Principle | Application to MTUI |
| --- | --- |
| Single Responsibility | Separate navigation, menus, playback, accounts, and rendering. The next step is to reduce the amount of state each component is allowed to modify. |
| Open/Closed | Use traits when multiple implementations need to be interchangeable under the same contract. For a finite set of states or commands, enums and exhaustive matching remain appropriate. |
| Liskov Substitution | Implementations of the same trait must preserve the same contract, including error behavior, cancellation, and event ordering. The compiler checks types and signatures; tests must still verify behavior. |
| Interface Segregation | When abstraction is needed, divide it by capability, such as playback or search. Avoid a single provider trait that includes every account, cover, lyric, and audio function. |
| Dependency Inversion | Messages between App and workers already reduce coupling to background work. App still holds concrete `Player` and `SourceWorker` types; add ports or traits only when there is a clear need to replace implementations. |

Traits do not automatically make code cleaner. A trait with only one implementation and no requirement for substitution can add reading overhead without providing a benefit. Ownership does not automatically ensure a sound division of responsibilities either.

Official references: [modules and privacy](https://doc.rust-lang.org/book/ch07-02-defining-modules-to-control-scope-and-privacy.html), [traits and shared behavior](https://doc.rust-lang.org/book/ch10-02-traits.html).

## Areas for Further Improvement

- `App` still has many fields for browsing, accounts, and settings. Transport and sign-in session state already have `PlaybackState` and `SessionState`. Page loading status is derived directly from the pending navigation request. Browsing data could be grouped further so that changes are restricted to methods.
- The renderer still receives `&mut App` to update the viewport, selection, and image plans. Separating read-only view data from layout feedback would strengthen this boundary.
- `source` still contains both shared models and YouTube-specific models. If support for another provider is actually added, identify the common models and each provider's capabilities before introducing abstractions.
- `app/playback/mod.rs` is still relatively large. Recovery and queue dispatch could be split out further once ownership of their state is clear. Avoid splitting code solely by line count while continuing to pass the entire App into every function.

## Playback and stream resolution

`PlaybackState` owns pending requests, deferred seeks, recovery, errors, end-of-track handling, the auto-skip budget, and listening progress. Each pending seek belongs to a specific track request. Selecting another track, stopping, or cancelling resolution clears the associated seek.

`mtui-resolver` asks YouTube's player API for a song's HLS playlist, which lists the complete song as AAC segments of five to seven seconds. It runs entirely inside MTUI, without an account except for the case below, and never starts another program. A playlist is remembered together with its URL, so a seek only fetches the segment for that time.

A playback request starts stream resolution, and so does the end of a song: with 45 seconds left, the song that follows is resolved on a thread of its own, and the player fetches its first segment. When the song ends, `App` hands the player that stream directly. Moving the cursor and editing the queue otherwise leave the resolver idle.

`player/hls.rs` fetches up to five segments ahead. When YouTube refuses one because its link expired, the player asks `App` for a new playlist and continues at the same segment, after checking that both playlists divide the song identically. Downloads in `source/local/fetch.rs` read the same segments, and `source/local/m4a.rs` puts them in an M4A file. `source/local/mp3.rs` and `source/local/flac.rs` are the encoders for the other formats. Everything passes through in small pieces, so the length of a song does not matter for memory.

Age-restricted songs are the only ones asked for with the account, and only if `Settings::age_restricted_songs` is on, as it is by default, and YouTube refused the song without it. `source/worker` makes that decision (`may_use_account`); the preparation thread and downloads have no way to pass an account. `restricted.rs` sends only the player request with it, once per song, and a second time only if a saved copy of the script below turned out to be too old. The answer contains a puzzle which only YouTube's own player script solves. `script/` is a small interpreter for that script: it reads the text from disk piece by piece, reads a function only when it is called, and offers no files, network or other access. It is limited in time, depth and number of objects, and everything it created is freed after one answer; at most about 5 MB. These songs come as MPEG-TS with a picture, from which `transport.rs` keeps the AAC sound, so the player sees ordinary segments.

`session/helper.rs` opens Google's form instead of YouTube Music, whose page alone makes a webview take several hundred megabytes. When the form leads back to Music, it opens `robots.txt` of the same site in its place and asks from there whether the session is accepted. The full page opens only if it is not.

`session/renewal.rs` keeps that session accepted. It sends the request that YouTube's own `RotateCookiesPage` sends, at the interval YouTube returns, and writes the changed cookies back only if the saved sign-in is still the one it sent. `session::rejected` is the other way in: `catalog/home.rs::call` and `as_account` use it to renew the session and repeat a request that YouTube turned down. An unreachable server never marks the sign-in as expired; only a refusal does. Because the cookies change, everything that has to recognize an account compares `Cookies::account_key`, never the whole header.

A live stream's playlist only lists its latest segments. MTUI starts 30 seconds behind the end, asks for the playlist again before that runs out, and continues by segment number, so nothing is heard twice or left out. After a pause longer than the playlist reaches back, playback continues at the latest moment. A stream that adds nothing for two minutes has ended.

The player can also read a song that is one audio file. HTTP reads feed a bounded compressed audio buffer. A decoder thread fills reusable PCM blocks. The output callback takes ready samples without waiting for network reads or decoding. If it runs out, it emits silence until a refill threshold is reached. Only consumed audio advances the stream clock. When a replacement requires a different file, the player samples that clock after opening the new stream to avoid replaying audio heard during the network wait.

`App` dispatches commands and writes the journal. A listening checkpoint is marked as sent only after a successful write to the durable outbox. Canonical metadata does not change the nonce or the number of seconds listened. The UI reads `App::now` and snapshots through the existing APIs.

See the [playback benchmarks](playback-benchmark.md) for memory measurements and recovery scenarios.

## Post-Refactor Checks

```powershell
./scripts/test.ps1 -Suite Smoke
./scripts/test.ps1 -Suite Full
```

The Full suite runs all targets across the entire workspace and Clippy with `-D warnings`, uses an isolated data profile, and leaves the designated live/account/audio tests ignored.

See the [testing guide](testing.md) for the limitations of headless checks and instructions for testing audio, terminal behavior, and the tray on a real operating system.