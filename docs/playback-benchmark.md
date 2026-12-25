# Playback and resolver measurements

## Scope

These measurements describe the resolver up to v0.12.1. It has since been replaced by one that needs no helper programs; see the [architecture guide](architecture.md#playback-and-stream-resolution).

These Windows release measurements compare commit `30fac52`, the updated resolver with the original player, and the updated resolver with the new PCM queue. The temporary test executable uses the production resolver, completion worker and player with a small driver in place of the UI. It requests a complete URL after native startup and sends a recovery request when the player asks for one. Playback volume was zero. No account cookies were used.

## Public stream

Each trial started a fresh process and played 25 seconds of the same YouTube track (`14OBXAjgj7U`, AAC itag 140). The order varied across three rounds. Times are relative to the start of the request. The fast URL starts playback while the resolver works on a verified URL for the rest of the track.

All times and RAM figures are medians of the three trials except for the longest callback gap. Each trial contributed its own median process memory and its own peak for the helpers.

| Metric | Original | Resolver only | Both |
| --- | ---: | ---: | ---: |
| Fast URL (ms) | 312 | 342 | 293 |
| First callback (ms) | 338 | 367 | 320 |
| Complete URL (ms) | 7,086 | 3,382 | 3,288 |
| Longest callback gap (ms) | 12 | 12 | 11 |
| Test process (MiB) | 5.48 | 5.49 | 5.68 |
| Helper peak (MiB) | 292.51 | 49.45 | 49.36 |

Complete URL times in trial order were 21,298 / 7,019 / 7,086 ms for the original, 3,382 / 3,465 / 3,282 ms for the resolver change and 3,369 / 3,212 / 3,288 ms for both changes. All three combined runs used the lightweight path and reported zero inserted silence after startup. The third original helper sample included an unrelated process, so a separate run with a helper name filter replaced that memory sample only.

The first callback measures when Rodio starts pulling samples. It can include startup silence. The complete URL time includes retries up to the first successful result. Network conditions, server responses and concurrent CPU load varied. Three runs on one track give a useful comparison but cannot establish a general latency guarantee.

A separate 76-second run with both changes obtained the fast URL at 317 ms and the complete URL at 3,546 ms. The longest gap between sample callbacks was 11 ms with no measured silence inserted after playback started. Median and peak private working set were 6.08 and 6.67 MiB for the test process. Helper processes peaked at 49.41 MiB.

## Controlled playback tests

The loopback HTTP server served the same M4A file with byte ranges for each run. The driver stopped at eight seconds of media time. Each case ran once per variant. The numbers below are the largest observed intervals between Rodio sample callbacks in milliseconds.

| Scenario | Original | Resolver only | Both | Playback observation |
| --- | ---: | ---: | ---: | --- |
| Continuous stream | 11 | 10 | 11 | No long callback gap |
| HTTP 403, fresh URL at 0.9 s | 11 | 11 | 11 | No long gap, no inserted silence with both changes |
| HTTP 403, fresh URL at 6.9 s | 1,107 | 1,108 | 11 | New player still inserted 1,102 ms of silence |
| Reopen another revision, 600 ms delay | 11 | 11 | 10 | Reported position moved backwards by 1,210 and 1,230 ms with the original player. No backwards jump with both changes. |
| Decoder sleeps for 150 ms on the 100th AAC packet | — | 161 | 11 | PCM queue absorbed the delay with no inserted silence. |

The decoder delay was injected only into the benchmark copies. Both decoder probes used the new resolver with a local URL. Only the two player variants were measured.

The HTTP 403 cases cut the first URL off at 98,304 bytes, about 5.85 seconds of audio. The late case deliberately ran out of data. Silence keeps the output device fed but the listener still hears the interruption. The media clock excludes these silence frames. For the reopen test the driver changed the file revision at 0.9 seconds and the server delayed the new initial range. Reaching eight seconds of media time took 8.87, 8.83 and 8.12 seconds respectively.

## Measurement limits

- A Rodio source hook sampled callback timing every 5 ms of audio. The new PCM source also counted silence emitted after the first real sample. The original player had no corresponding silence counter. These are software measurements, with no recording at the speakers.
- Windows `QueryWorkingSet` sampled private resident pages about every 120 ms. The main process figures exclude the first 750 ms. Each helper peak is the largest simultaneous sum for the sampled child process tree, including yt-dlp, console hosts and Deno when used. Brief peaks can be missed. The UI, cover cache and sign-in workload are outside this test.
- The PCM pool has 24 blocks of 1,024 frames, or 192 KiB for stereo f32 per stream. This is additional to the compressed audio ring and packet cache. Median private memory during uninterrupted loopback playback was 2.86, 2.81 and 3.19 MiB respectively.
- The lightweight yt-dlp attempt can fail. An earlier iteration fell back to Deno and reached about 290 MiB of helper memory. The final resolver allows one fresh lightweight URL after a failed probe within the first five seconds. The full fallback remains available, so low helper peaks are conditional.
