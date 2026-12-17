# Playback crossfade and audio quality

## Playback lifecycle

The Zustand queue chooses the current track and its successor. Native playback assigns an ordered selection and a request ID. The Rust player checks for a usable audio file in SQLite and the managed cache directory. On a catalog miss, it resolves the provider stream. For YouTube Music, the existing yt-dlp resolver handles URL expiry, prefetch, request coalescing and bounded recovery before mpv starts decoding. Native mpv events supply position, duration, and end-of-track state to the queue.

mpv's normal `loadfile replace` plays one item at a time. Gapless output can keep the device open between tracks. Real overlap needs two concurrent playback sessions, so Linux starts a second private mpv process on the first eligible preparation. Both sessions use the existing resolver, IPC, process reaping, and audio cache protection. The primary session is sufficient when crossfade is off from startup.

## Crossfade

- **Settings.** Off is stored as zero. Enabling starts at four seconds. The duration selector accepts one through twelve seconds. Rust validates the range and the shared-output requirement. Playback settings are stored in the existing SQLite preferences record. The WebView receives an update after the write succeeds.
- **Preparation.** The queue asks for the next track near the end of the current one. The spare mpv session decodes the next track at zero volume, pauses, and seeks back to its start. Each preparation belongs to the current request and queue position. The queue advances after the Rust player confirms that the incoming session is playing.
- **Mixing.** The native coordinator steps the audio levels at roughly 25 ms intervals and compensates for mpv's cubic volume curve to keep the sum of linear gains at the master level. The overlap is limited by the outgoing time remaining and half the incoming duration. A short incoming track delays the start until the shorter overlap window. Pausing pauses both sessions and freezes the ramp. Mute and master volume apply to both sessions. [mpv mixer source](https://github.com/mpv-player/mpv/blob/master/player/audio.c)
- **Cancellation.** Manual Next and Previous follow the ordinary immediate playback path. Seeking, stopping, and selecting a new track retire the preparation or outgoing tail. Queue edits invalidate a preparation when the next track changes. The coordinator can restore the outgoing session if an edit races with an unacknowledged handoff. If preparation fails or finishes too late, the queue uses the ordinary end-of-track path. An unresponsive spare process is retired and can be recreated on a later transition.
- **Sources.** Local files, YouTube Music, and SoundCloud can be prepared. MassiveMusic uses ordinary transitions because its playback reporting currently tracks one active play. Crossfade requires Linux and a device that can mix two streams. Repeat One uses the ordinary restart path.

## Streaming quality and disk files

Best available and Data saver select yt-dlp's best or lowest available audio-only format for a YouTube Music track. Output depends on the formats offered by the source and extractor. Other providers use their existing stream selection, and local files play at their original quality. Data saver requires the native yt-dlp executable. Changing the setting affects new selections, including the next prepared track. [yt-dlp format selection](https://github.com/yt-dlp/yt-dlp#format-selection)

The audio file cache and the stream URL cache have separate lifecycles.

| Storage | Identity and behavior |
| --- | --- |
| In-memory resolver | Each quality has its own expiring URL and in-flight extraction cache. Each URL cache holds up to 256 entries. Preparation and foreground playback can share an extraction for the same quality. The existing Best available worker and recovery path remain in use. |
| SQLite and managed audio files | Schema version 9 keys both files and ingest jobs by provider, track, and quality. Ingest deduplication, failure state, restart recovery, and file promotion use that key. The variant directory keeps files distinct. Playback validates the exact selected variant. |
| Existing files | Migration keeps previous rows and files under the legacy key. Unknown-quality YouTube Music files remain visible to cache accounting and cleanup. An exact quality lookup misses those rows and resolves a stream. |
| Limits and diagnostics | All variants share the configured disk limit and existing LRU eviction. Playback leases protect the exact file in use. Usage counts bytes for all ready files. The ready-track counter counts each provider track once. |

Production catalog ingestion remains blocked by the application's streaming-only storage policy for YouTube Music, SoundCloud, and MassiveMusic. The native app uses the exact variant lookup, while the managed file ingestion tests exercise the pipeline with controlled WAV files. Automatic disk population requires a provider integration with permission to store audio and a fetcher for that provider. See the [provider storage policy](../src-tauri/src/audio_cache.rs) and [YouTube terms](https://www.youtube.com/static?template=terms).

## Verification

Run the standard checks and the mpv integration tests separately. The latter use installed Linux mpv processes and isolated fixtures.

```sh
npm run typecheck
pnpm exec vitest run src
pnpm exec playwright test --workers=2
cargo test --manifest-path src-tauri/Cargo.toml
cargo test --manifest-path src-tauri/Cargo.toml native_crossfade -- --ignored
cargo test --manifest-path src-tauri/Cargo.toml player::engine::readiness_tests -- --ignored
npm run tauri build -- --no-bundle
```

The crossfade integration tests check the cue point, concurrent decoded playback, the volume curve, pause and mute, tail cleanup, disabled playback, short-track timing, seek invalidation, stop, and ordered replacement. The queue tests check automatic acknowledgement, late events, a removed next track, seeking, and manual transport. The cache tests cover exact variant hits and misses, duplicate requests, failures, reopen, file validation, usage, limits, and eviction protection. Playwright covers both settings, restoration, an unavailable extractor, and a failed native save through the Settings IPC fixture.

### Native Linux results

The desktop app restored three seconds and Data saver after a quit and restart. In a separate run, a three-second setting produced approximately 2.75 seconds of measurable overlap between generated 440 Hz and 880 Hz files on a dedicated Linux audio sink. At the middle of the overlap, each tone measured approximately half its steady-state amplitude. Neither tone fell below the measurement threshold at the same time during that transition. With crossfade off, the files played consecutively without sustained overlap and the app used one mpv process. Native transport also selected the expected tracks with Next and Previous, sought within the current file, and applied a volume change.

The same live YouTube Music track played as AAC with Data saver and Opus with Best available. A native transition also advanced between two YouTube Music tracks. The source format and bitrate depend on the catalog item. SoundCloud overlap requires credentials for a live test. The tests cover behavior on shared Linux audio output. Device-specific latency can shorten the audible overlap below the configured maximum.

The final checks passed with 177 frontend tests, eight Playwright tests, 524 Rust tests in the standard suite, and eight Linux mpv integration tests run explicitly. The standard Rust suite had 520 passing tests in the pre-change baseline. The optimized Linux Tauri build completed with `--no-bundle`.

## Files changed

| Area | Files |
| --- | --- |
| Native playback | [player/mod.rs](../src-tauri/src/player/mod.rs), [player/engine.rs](../src-tauri/src/player/engine.rs), [player/stream.rs](../src-tauri/src/player/stream.rs), [player/crossfade.rs](../src-tauri/src/player/crossfade.rs) |
| SQLite and managed audio cache | [db.rs](../src-tauri/src/db.rs), [audio_cache.rs](../src-tauri/src/audio_cache.rs), [audio_ingest.rs](../src-tauri/src/audio_ingest.rs) |
| Native settings and command registration | [settings.rs](../src-tauri/src/settings.rs), [lib.rs](../src-tauri/src/lib.rs) |
| Settings and playback UI | [SettingsView.tsx](../src/views/SettingsView.tsx), [settingsApi.ts](../src/services/settingsApi.ts), [engine.ts](../src/playback/engine.ts), [mpvEngine.ts](../src/playback/mpvEngine.ts), [playerStore.ts](../src/store/playerStore.ts) |
| Frontend tests | [playerStore.crossfade.test.ts](../src/store/playerStore.crossfade.test.ts), [playerStore.rapidSkip.test.ts](../src/store/playerStore.rapidSkip.test.ts), [settings.spec.ts](../tests/settings.spec.ts) |
