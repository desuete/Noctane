# Noctane · Black in Space

These screenshots come from the Linux Tauri window in an isolated X11 session. The local collection contains quiet test MP3s with embedded covers from the project and system wallpapers. The timed lyrics are test sidecars. Search, artist and online release screens use live catalog responses. The screenshot collection has no runtime dependencies.

| Area | Screenshots |
| --- | --- |
| Listening | [Home](home.png) · [Expanded player](expanded.png) · [Queue](queue.png) · [Lyrics](lyrics.png) |
| Discovery | [Search](search.png) · [Artist](artist.png) · [Discography](discography.png) · [Online album](online-album.png) |
| Library | [Album grid](library.png) · [Compact view at 960 × 640](compact.png) · [Local album](album.png) · [Liked Songs](liked.png) |
| Playlists | [Track list](playlist.png) · [Edit playlist](edit.png) |
| Settings | [Appearance](appearance.png) · [Integrations](integrations.png) |

## Design and behavior

Home keeps the listening shelves. The library separates albums, artists, playlists, songs, likes and downloaded files so users can browse one collection at a time. Queue and Lyrics share a drawer with transport controls. The expanded player uses the main workspace.

The theme in `src/index.css` uses near-black backgrounds, neutral surfaces, Inter and a configurable violet accent. Press feedback takes 80 ms, control feedback and dismissal take 140 ms, page changes take 180 ms, and overlay, artwork and layout transitions take 200–240 ms. System and app motion preferences apply to transitions, animations and smooth scrolling.

The original library exposed reads for likes and playlists. SQLite schema 10 adds a playlist description and keeps existing rows. Local likes, playlist edits and duplicate playlist entries use the existing database. Online likes are stored on this device. Downloads lists imported files in the selected folder. Synchronized lyrics come from a matching local .lrc file.

## Verification

- TypeScript and the production Vite build passed. Vitest passed 180 tests. Playwright passed eight tests with the repository’s simulated desktop backend. Rust passed 525 tests with 14 ignored.
- An additional Chromium pass checked 30 application states at each of 960 × 640, 1280 × 800 and 1720 × 1000, including all 14 settings sections. The tested containers had no horizontal overflow. The reduced-motion pass measured a maximum CSS duration of 0.01 ms.
- In the development build, 30 progress updates advanced the timeline without rendering Home, the sidebar or the player bar again. React Strict Mode called the progress component twice per update.
- Native checks covered local import, playlist editing, startup persistence, local and online playback, seeking, track changes, likes, queue removal, lyric seeking, dialogs and keyboard navigation. Audio was muted for these checks.
- Live account sign-in, Discord delivery, hardware media keys and audio quality were not verified.
