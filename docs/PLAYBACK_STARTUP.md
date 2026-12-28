# Playback startup measurements

## What changed

The largest delays came from extracting media URLs and recovering from CDN rejections. Disk lookups, URL cache hits and mpv IPC each took well under a millisecond in the median case. A cached URL still needs a working CDN connection, decoding and audio output.

The existing performance log contained 269 play commands. Of those, 228 completed successfully and 41 returned an error, a count that includes superseded requests. The first media request received HTTP 403 on 54 plays. All 54 repeated the same URL and received 403 again. Thirteen also received 403 after a fresh extraction. The median recovery time across 32 successful retries was 6,279 ms.

| Historical stage | Median | 90th percentile |
|---|---:|---:|
| Frontend action to native dispatch | 44 ms | 88 ms |
| Target preparation, including preferences and disk lookup | 407 µs | 862 µs |
| URL cache lookup | 15 µs | 58 µs |
| Direct yt-dlp CLI extraction, including prefetch | 2,133 ms | 3,000 ms |
| Combined client extraction | 4,892 ms | 8,047 ms |
| Successful command with a URL hit | 128 ms | 5,443 ms |
| Successful command joining an extraction | 1,563 ms | 8,494 ms |
| Successful command starting an extraction | 2,260 ms | 5,846 ms |

These are separate stage distributions. The historical log ends at engine events and has no output sample timestamps. Independent 1 KiB range probes on the three live tracks all returned HTTP 206 with no redirects. DNS took about 3–10 ms, connection through TLS about 22–32 ms including DNS, and the first byte arrived in 55–208 ms. Verification remained enabled.

## Click to first audio at the sink

The test ran a Linux Tauri debug binary with a production-mode React test entry point, a prepared mpv 0.42.0 process and an isolated PipeWire sink. It clicked the real catalog row button with autoplay off. The path included the store, Tauri IPC, Rust resolution and mpv. A 48 kHz stereo monitor requested 5 ms latency and detected the first signal above the noise threshold. Each measured click matched one output burst. The test correlated WebView and monitor wall times on the same host. Production stage timings use monotonic clocks.

| Scenario | Plays per version | Before median | After median |
|---|---:|---:|---:|
| Live YouTube Music, URL miss | 3 | 2,238 ms | 1,656 ms |
| Live YouTube Music, immediate replay | 3 | 72 ms | 76 ms |
| Local HTTP tone, URL miss with fixture resolver | 13 | 78 ms | 80 ms |
| Local HTTP tone, URL hit | 13 | 71 ms | 71 ms |
| Local HTTP 403 followed by a working URL | 5 | 85 ms | 81 ms |

The same three tracks ran in the same order. Their uncached times were 8,372 / 2,238 / 1,900 ms before and 1,728 / 1,291 / 1,656 ms after. Warm times were 56 / 72 / 271 ms before and 59 / 76 / 282 ms after. One track had previously exhausted 403 recovery and another had previously returned a restriction error. Both played on retest, including on the baseline. The baseline needed one checked refresh that took 6,034 ms. An intermediate optimized run needed a refresh on a different track and completed that extraction in 1,019 ms. The final run had no 403s. These small samples reflect changing network and provider conditions.

In the final live run the three initial extractions took 1,264 / 1,100 / 1,146 ms with yt-dlp 2026.12.12. The median disk lookup took 245 µs and the median URL hit took 13 µs. Median mpv load command write and reply intervals were 257 and 302 µs. From load dispatch to file-loaded, misses took 423 / 129 / 242 ms and hits took 9 / 11 / 11 ms. mpv initialized once before the clicks in 203 ms. The minimal test view had a median action-to-invoke time below the WebView's 1 ms resolution. It does not measure a large library rendering under load.

Two additional valid disk-cache plays reached the sink in 61 and 70 ms. A size-matched corrupt entry failed decoding and recovered through the HTTP fixture in 74 ms. All 34 controlled starts produced output. The five 403 cases made five rejected media requests in total, down from ten.

The sink excludes speaker, DAC and Bluetooth delays. Quiet introductions can cross the threshold late. For example, the last live replay reported mpv restart in the UI at 43 ms, a positive audio clock at 66 ms and signal at 282 ms. Use the sink measurements for output comparisons. Warm URL latency was essentially unchanged.

## Playback path and diagnostics

1. The store selects the track and enters loading together. It sends Play before queue warming. Hover, focus and visible rows can warm likely tracks. The next two queue positions follow shuffle and repeat. Replacing the queue retires obsolete pending retries.
2. Rust admits the latest selection before resolving. It checks provider availability, quality and protected disk files. A bad cached file can fall back to streaming without modifying the audio file. A local library file has no streaming fallback.
3. Native YouTube Music playback uses yt-dlp. InnerTube search and recommendations run separately. A hit reuses the quality-specific URL. Concurrent requests join an existing extraction. Linux defaults to a version-checked worker for `/usr/bin/yt-dlp`, shared across quality modes. Custom launchers retain CLI behavior. Set `NOCTANE_EXPERIMENTAL_YTDLP_WORKER=0` to force the CLI. The two quality caches retain their separate 256-entry limits and 10-minute maximum age. Other provider resolutions share work and retain their five-minute ceiling. Signed expiry can shorten either lifetime.
4. A rejected URL gets one fresh resolution. Only transient transport failures qualify for one retry of the same URL. Checked extraction tries direct audio before the broader client fallback. Rate limits, verification and restrictions surface without repeated speculative attempts. The player respects source readiness timestamps and keeps TLS verification enabled.
5. The existing mpv session handles replacement. A matching playback restart confirms startup. Loading, stale generations and failed loads cannot claim a successful start. The browser fallback uses the media playing event and can refresh a rejected catalog URL once.

Use **Settings → Playback diagnostics** to export recent attempts. Group events by operation ID. The export can include YouTube video IDs, which reveal listening history. Playback timing events omit media URLs, paths, headers, titles and raw provider diagnostics.

| Event | Interpretation |
|---|---|
| `playback.dispatch` | Click to action when the WebView supplies a click timestamp, then action to invoke |
| `playback.command_started`, `audio_cache.file_hit`, `audio_cache.file_miss` | Admission and disk lookup |
| `play cache resolved`, `playback.stream_resolved`, `yt-dlp extraction attempt` | URL hit, join, extraction profile, backend and timing |
| `playback.stream_readiness` | Time waiting for provider availability |
| `playback.mpv_command_started:loadfile`, `playback.mpv_command_completed:loadfile` | IPC queue, write and reply intervals |
| `playback.mpv_file_loaded`, `playback.mpv_restart` | File readiness and playback restart since dispatch |
| `playback.mpv_first_audio_pts`, `playback.first_audio_clock` | First observed positive mpv clock and WebView receipt time, including elapsed time from click if known |
| `playback.stream_failure`, `playback.cache_failure`, `playback.command_failed` | Failure stage, category or HTTP status and attempts where available |

## Verification

Run the following from the repository root with the usual build environment. The ignored player subset requires Linux and mpv.

```sh
npm run typecheck
node_modules/.bin/vitest run src
cargo test --manifest-path src-tauri/Cargo.toml --locked
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib player:: -- --ignored --test-threads=1
npm run tauri -- build --no-bundle --ci
```

TypeScript checks, 196 frontend tests and 765 enabled Rust tests passed. Of 17 opt-in Rust tests, all 11 player tests passed separately with real mpv. Six live catalog and diagnostic tests were skipped. The player tests cover rapid replacement, late selection delivery, cancellation, cache reuse, coalescing, corrupt media, expiration, timeouts, rate limiting, worker fallback and crossfades.

The live tracks and output monitor were a separate measurement using a temporary profile. All 40 final live and controlled starts had correlated dispatch, file load, restart, audio clock and completion events. Windows, physical speaker latency and other live providers remain unverified.
