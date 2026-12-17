# Noctane Settings audit

This audit covers the Settings interface and its frontend, Tauri, SQLite, OS integration, and playback paths. The original classification describes the code before this audit. **Functional** means a real action or readout already existed, **partial** means part of its behavior or restoration was missing, **UI-only** means the row had no behavior, and **broken** means its existing integration failed. Read-only rows are identified in the table.

The verification column distinguishes browser testing with an IPC fixture (**PW**), Rust tests against the real persistence or protocol implementation (**Rust**), **Native** optimized Linux desktop checks, and **Pending** checks that still need a service, hardware, a supported platform, or a feature implementation. Browser reload against an IPC fixture exercises UI restoration only. SQLite reopening tests and native restarts verify backend persistence.

| Category | Setting or action | Before | Current behavior | Persistence | Verification |
| --- | --- | --- | --- | --- | --- |
| Account | Account status, sign in, view profile | Partial | Uses the restored authenticated Supabase identity. Unavailable and offline sessions have separate states. | Supabase and OS credential store | Native sign-in and identity restore through a local Auth test server, plus Rust and PW. Live project pending. |
| Account | Sign out | Partial | Checks the remote response and reconciles the displayed state after local credential cleanup. | Supabase and OS credential store | Native logout through a local Auth test server, plus Vitest and Rust. Live project pending. |
| Account | Username | UI-only | Saves the account’s display handle in authenticated user metadata. Account identity stays attached to its server ID. | Supabase user metadata | Native validated save and re-opened session through a local Auth test server, plus Rust. Live project pending. |
| Account | Email | UI-only | Sends an authenticated email-change request and reports pending verification. | Supabase Auth | Rust input validation and PW availability. Verify email delivery with a configured project. |
| Account | Password | UI-only | Sends an authenticated password change, subject to the project’s password and reauthentication policy. | Supabase Auth | Rust input validation and PW availability. Live credentials required. |
| Account | Supabase project URL | Broken IPC contract | Verifies the configured project against its Auth settings endpoint before saving the URL and key together. Packager configuration is presented as managed. | SQLite or deployment configuration | Native verified configuration with a local Auth test server, plus PW and Rust validation. Live project pending. |
| Account | Supabase publishable or anon key | Broken IPC contract | Accepts a public key or anon JWT. The saved key is never returned to the WebView. | SQLite or deployment configuration | Native verified configuration with a local Auth test server, plus PW and Rust validation. Live project pending. |
| Account | Google OAuth client ID | Broken IPC contract | Validates and stores a desktop client ID, or uses existing deployment configuration. | OS credential store or environment | Rust, PW. Live Google credentials required. |
| Account | Google desktop client secret | Missing | Accepts the desktop credential when required by the OAuth client, or uses the saved value. | OS credential store or environment | Rust, PW. Live Google credentials required. |
| Account | Connect Google / finish sign-in | Broken | Opens the system browser and validates the loopback state before exchanging the code through backend-owned PKCE. | OS credential store | Rust callback validation and PW UI flow. Live Google credentials and consent required. |
| Account | Google connection status | Partial | Reads the persisted profile and refreshes the session. Surfaces refresh errors. | OS credential store | Rust, PW. Live Google credentials required. |
| Account | Disconnect Google | Broken | Requests token revocation and clears local session keys, reporting failures. Keeps the desktop OAuth client configuration. | OS credential store | PW contract coverage. Live Google credentials required. |
| Account | Devices | UI-only | Remains unavailable pending a trusted device/session listing and revocation service. | — | Blocked by account service. |
| Account | Account deletion | UI-only | Remains unavailable pending an authenticated server-side account deletion workflow. | — | Blocked by account service. |
| General | Language | Functional for English only | Displays the installed English language. | Built-in locale | PW loads English. Translation resources required for other languages. |
| General | Decimal mark | UI-only | System, point, and comma formatting on cache usage and import counts. | WebView local storage | PW selection and restore. |
| General | Launch when I sign in | UI-only | Reads and writes real user-level OS startup registration. | OS autostart registration | Native wrote and removed the correct XDG autostart entry. OS login itself was outside the test. |
| General | Start minimised | UI-only | Applies saved window state on native app launch. | SQLite | Native restart started minimized. PW and Rust reopen also passed. |
| General | Open on | UI-only | Opens Home, Library, Liked Songs, or Search on launch. | WebView local storage | Native restart opened Library. PW reload also verified active navigation. |
| General | Show tray icon | UI-only | Adds/removes the native tray icon with Open and Quit actions. | SQLite | Native creation was accepted and persisted. Rendering and menu interaction require a tray host. |
| General | When I close the window | UI-only | Quits, minimises, or hides to the tray. Close-to-tray requires a tray. The frontend changes to minimise when the tray is disabled. | SQLite | Native Close minimized without quitting, and Quit exited. PW checks tray dependencies. Tray-host menu interaction remains pending. |
| General | Update automatically | UI-only | Remains unavailable until a signed update channel is published. | — | Blocked by release signing and distribution. |
| Appearance | Color mode | Functional | Dark, light, and live system color-scheme tracking. | WebView local storage | PW checks DOM theme and system changes. |
| Appearance | Accent color | Functional | Applies Violet, Blue, Teal, Amber, Rose, Graphite, Silver, Platinum, or White globally. | WebView local storage | PW applies/restores Blue. |
| Appearance | Density | Functional | Compact or comfortable spacing. | WebView local storage | PW checks DOM density. |
| Appearance | Interface sounds | UI-only | Plays a brief UI tone for interactive clicks when enabled. | WebView local storage | PW checks restore. Audible output pending. |
| Appearance | Ambient glow | Functional | Turns the color layer off or on. | WebView local storage | PW verifies canvas visibility. |
| Appearance | Reduce motion | Functional | Disables decorative animation and honors OS reduced motion. | WebView local storage | PW verifies root preference. |
| Appearance | Glass blur | Functional | Applies a shared glass blur radius. | WebView local storage | PW adjusts/restores. |
| Appearance | Glass opacity | Functional | Applies a shared glass opacity value. | WebView local storage | PW adjusts/restores. |
| Background | Mode | Functional | Fluid, Glow, Custom, and Plain backgrounds. | WebView local storage | PW switches Plain and Custom and restores. |
| Background | Color 1 | Functional | Updates first background color in colored modes. | WebView local storage | PW adjusts/restores. |
| Background | Color 2 | Functional | Updates second background color in colored modes. | WebView local storage | PW adjusts/restores. |
| Background | Color 3 | Functional | Updates third background color in colored modes. | WebView local storage | PW adjusts/restores. |
| Background | Motion speed | Functional | Sets animated background speed. Static modes and reduced motion suppress animation. | WebView local storage | PW adjusts/restores. |
| Background | Brightness | Functional | Sets background illumination. | WebView local storage | PW adjusts/restores. |
| Background | Film grain | Functional | Sets grain overlay opacity. | WebView local storage | PW adjusts/restores and includes it in a look. |
| Background | Vignette | Functional | Sets vignette strength. | WebView local storage | PW adjusts/restores. |
| Background | Saturation | Functional | Adjusts background color saturation. | WebView local storage | PW adjusts/restores. |
| Background | Hue shift | Functional | Shifts background hue. | WebView local storage | PW adjusts/restores. |
| Background | Name / save / apply look | Partial | New looks include all four effects. Existing presets apply their saved fields. | WebView local storage | PW saves, applies, and reloads a look. |
| Playback | Audio engine status | Functional | Shows the chosen mpv or HTML engine. Native audio controls are disabled when unavailable. | Read-only engine state | PW and native integration. |
| Playback | Output volume | Partial | Updates the active engine and shared player state. Displays application or storage errors. | WebView local storage | Native mpv reported the selected 38% volume after restarting. PW also validated reload. |
| Playback | Autoplay similar music | Broken restore | Restores from SQLite, serializes writes, and rolls back if the latest save fails. | SQLite `queue.autoplay` | Native SQLite setting persisted across restart. PW change and reload and Vitest queue-refill coverage passed. |
| Playback | Gapless playback | UI-only | Uses mpv compatible-format gapless mode. Network and loading delays can still cause gaps. | SQLite | Native mpv reported the saved value after restart. Gapless transitions between specific recordings remain unverified. |
| Playback | Crossfade | UI-only | Remains unavailable. Seamless overlap requires two simultaneous playback streams. | — | Missing overlapping-track engine support. |
| Playback | Normalize volume | UI-only | Applies mpv ReplayGain for tracks tagged with ReplayGain metadata. | SQLite | Native mpv reported track ReplayGain after restart. Tagged-audio output levels remain unverified. |
| Playback | Skip silence | UI-only | Configures mpv’s silence-removal audio filter. | SQLite | Native mpv reported the configured filter after restart. Audible effect and timing with recordings containing silence remain unverified. |
| Playback | Output device | UI-only | Enumerates mpv devices, validates the selected ID, and applies the native option. | SQLite | PW and mpv device enumeration. Physical device verification pending. |
| Playback | Streaming and download quality | UI-only | Remains unavailable. Resolver, ingest and cache identity currently use one quality per track. | — | Missing resolver and per-quality cache policy. |
| Playback | Equalizer | UI-only | Uses mpv filters for Flat, Bass boost, and Treble boost. | SQLite | Native mpv reported the saved bass filter after restart. Audible frequency response remains unverified. |
| Library | Music folders / Add folder | Partial | Saves validated canonical directory paths in SQLite and imports selected paths. Migrates the old WebView folder list. | SQLite | Native picker imported two tracks and restored the folder on restart. Rust validation/reopening and PW also passed. |
| Library | Rescan folder | Functional | Rescans the selected folder and reports the import result. | SQLite library | Native rescan passed, together with PW and scanner tests. |
| Library | Rescan all | Functional | Rescans the configured roots using the same importer. | SQLite library | Scanner tests. Native multi-root action pending. |
| Library | Remove folder | Partial | Removes the import root and leaves already imported track records available. | SQLite | Rust paths and PW remove. |
| Library | Scan progress and organisation | Partial | Shows real import events and errors. Existing Library column sorting is available. Folder scans include nested directories. | SQLite library | Rust scanner tests, PW scan result. Continuous folder watching remains unavailable. |
| Storage | Audio cache usage | Partial | Shows ready quota usage and independently measured bytes on disk. | File system and SQLite index | Native showed an actual 4 KB test file separately from zero ready audio. PW and Rust cache accounting passed. |
| Storage | Audio limit / Apply limit | Partial | Saves a finite positive limit and reports enforcement errors or protected entries over the limit. | SQLite | Native wrote and restored the 3.5 GB limit. PW invalid input and partial failure, and Rust cache tests passed. |
| Storage | Audio Unlimited | Functional | Persists unlimited mode without forcing an eviction. | SQLite | Rust cache tests and PW contract. |
| Storage | Audio Enforce limit | Partial | Runs native eviction and accurately reports a remaining overage. | Cache files and SQLite index | Rust and PW enforcement paths. |
| Storage | Clear audio cache | Functional | Uses native eligible-entry clearing with a confirmation and protection/failure counts. | Cache files and SQLite index | Rust cache protection tests. |
| Storage | Artwork cache usage | Partial | Displays ready quota usage and on-disk files separately. Shared ready artwork is counted once for the quota. | File system and SQLite index | Native showed an actual 8 KB test file separately from zero ready artwork. PW and Rust cache accounting passed. |
| Storage | Artwork limit / Apply limit | Partial | Saves the limit, applies it, and reports any remaining overage or enforcement error. | SQLite | PW and Rust artwork eviction. |
| Storage | Artwork Unlimited | Functional | Persists unlimited mode. | SQLite | Native wrote and restored Unlimited. PW and Rust also passed. |
| Storage | Artwork Enforce limit | Partial | Runs lease-aware eviction and surfaces an unmet target. | Cache files and SQLite index | Rust artwork eviction tests. |
| Storage | Clear artwork cache | Missing | Clears eligible artwork while preserving active leases and pinned entries. | Cache files and SQLite index | PW verified confirmation and the response. Rust covers the underlying invalidation. |
| Sources | YouTube Music on/off | Partial | Applies the enabled state to Home, catalog-play and prefetch admission. | SQLite | Native switching off removed the live catalog from Home and saved the disabled flag. PW and Rust service checks passed. |
| Sources | YouTube Music Test connection | Missing | Requests the real InnerTube Home feed. | SQLite health status | Native YouTube Music reached its public Home feed and updated the connection check. |
| Sources | SoundCloud on/off | Functional | Enables the adapter when setup and approval allow it. | SQLite | Rust provider eligibility. Live SoundCloud credentials required. |
| Sources | SoundCloud Client ID | Functional on Windows, broken Linux persistence | Verifies with the provider before accepting credentials and uses the Linux Secret Service in desktop builds. | OS credential store or environment | Rust configuration and provider eligibility. Live SoundCloud credentials required. |
| Sources | SoundCloud Client Secret | Functional on Windows, broken Linux persistence | Verified and saved with the Client ID. | OS credential store or environment | Rust configuration. Live SoundCloud credentials required. |
| Sources | SoundCloud Verify and save | Partial | Validates fields and checks the actual provider. Rejected credentials are reverted. | OS credential store and SQLite health | Rust credential behavior. Live provider pending. |
| Sources | SoundCloud Test connection | Functional | Records a real provider check and updates status. | SQLite health | Live SoundCloud credentials required. |
| Sources | SoundCloud Remove credentials | Functional | Removes OS-stored credentials and approval. Deployment configuration continues to apply. | OS credential store and SQLite approval | Rust credential behavior. Live credential round-trip pending. |
| Sources | SoundCloud approval | Functional | Gates SoundCloud use on confirmed approval. | SQLite | Rust provider eligibility. |
| Sources | MassiveMusic on/off | Functional | Enables an eligible adapter. Commercial keys, country and user data remain deployment configuration. | SQLite and environment | Rust provider eligibility. Commercial credentials required. |
| Sources | MassiveMusic Test connection | Missing | Runs the native provider check after configuration. | SQLite health | Commercial provider access required. |
| Sources | Provider state, capabilities, last check | Functional readouts | Shows the configured provider state and recorded response. | SQLite health, provider metadata | Rust provider-state tests and PW error display. |
| Sources | Local files / Open library | Functional | Opens the local library. | — | Browser navigation. |
| Sources | Source behaviour | Informational | The catalog’s existing matching and deduplication rules apply. | Catalog service | Existing Rust tests. No priority/duplicate controls were present. |
| Notifications | Track change notifications | UI-only | Sends a native notification when a different track begins. | WebView local storage | Native track notifications reached the D-Bus test listener. PW verified preference reload. |
| Notifications | New releases | UI-only | Unavailable pending a release subscription feed. | — | Missing catalog feed. |
| Notifications | Playlist updates | UI-only | Sends a native notification when the library observes changed playlist data. The current build cannot edit playlists from the Library UI and has no remote event feed. | WebView local storage | Native D-Bus notification verified after a seeded SQLite playlist change and a real refresh. PW verified the preference. |
| Notifications | Product news and tips | UI-only | Unavailable pending a published product feed. | — | Missing publisher feed. |
| Notifications | Do not disturb when fullscreen | UI-only | Suppresses native notifications when the Noctane window is fullscreen. | WebView local storage | Native Linux window-manager fullscreen suppressed delivery during a track change. Notifications resumed when fullscreen ended. PW verified the setting control. |
| Shortcuts | Jump to anything | Functional | Ctrl K opens the existing command palette. | — | Existing app event binding. |
| Shortcuts | Play/pause, next, previous | UI-only | Space, Ctrl Right, and Ctrl Left invoke the player with editable fields and dialogs excluded. | — | Native controls changed mpv state. Desktop shortcut test independently verified the global event path. |
| Shortcuts | Track menu | Functional | Existing track actions remain focusable and keyboard-activatable. | — | Existing frontend coverage. |
| Shortcuts | Use media keys | UI-only | Registers OS play/pause, next, and previous hotkeys with failure feedback. | SQLite and OS hotkeys | Native isolated X11 rejected media-key registration and kept the setting off. Successful registration and key delivery remain unverified. |
| Shortcuts | Global shortcuts | UI-only | Registers Ctrl Shift Space, Right and Left through native IPC. | SQLite and OS hotkeys | Native global hotkey resumed and changed tracks, including after app restart. PW also passed. |
| Privacy | Share what I’m listening to | UI-only | Gates Discord listening activity even when the integration is enabled. | WebView local storage | PW preference and preview. Live Discord required. |
| Privacy | Private session | UI-only | Stops Recently Played recording and clears Discord activity. | WebView local storage | Native IPC test listener saw the active Discord activity cleared. PW reload and preview passed. Live Discord required for end-to-end. |
| Privacy | Public profile | UI-only | Unavailable pending a published profile service with visibility rules. | — | Missing account service. |
| Privacy | Send anonymous usage data | UI-only | Displays Off because Noctane has no analytics sender. | — | PW verifies disabled state. |
| Privacy | Clear listening history | UI-only | Confirms and clears persisted local Recently Played entries. | WebView local storage | Native confirmation cleared local Recently Played. The PW action also passed. |
| Privacy | Export my settings | Functional | Copies saved appearance and WebView preferences without credentials. | Clipboard destination | Native GTK clipboard read back the exported preferences. |
| Advanced | Hardware acceleration | UI-only | Chooses WebGL or the 2D renderer for Noctane’s background. OS WebView rendering remains OS-managed. | WebView local storage | PW exercised the renderer switch. Native Settings visuals were inspected. |
| Advanced | Audio buffer | UI-only | Validates 20–2,000 ms and applies on next native audio-device open. | SQLite | Native mpv reported the applied 150 ms buffer. PW also passed. |
| Advanced | Exclusive mode | UI-only | Requests exclusive native audio output where the driver supports it. | SQLite | PW and mpv IPC accepts the option. Exclusive driver negotiation pending. |
| Advanced | Performance overlay | UI-only | Shows measured animation frame rate and active engine when enabled. | WebView local storage | Native frame rate and engine readout rendered. PW also passed. |
| Advanced | Developer mode | UI-only | Enables detailed artwork logging to the process console. | SQLite | Native save persisted and enabled developer output. PW and Rust reopening passed. |
| Advanced | Log level | UI-only | Filters file diagnostics to errors or enables standard/verbose output. | SQLite | PW selection and failed write. |
| Advanced | Performance logging | Functional logging, no control | Enables/disables persistent performance entries from Rust and the WebView. | SQLite, app data log | PW and Rust settings tests. |
| Advanced | Artwork logging | Functional logging, no control | Enables/disables persistent artwork entries from Rust and the WebView. | SQLite, app data log | PW and Rust settings tests. |
| Advanced | Open Artwork Debug Log | Partial | Opens the real log through the system opener and reports errors. | App data log | PW checked the response. Native opening requires an installed handler. |
| Advanced | Export Diagnostics | Functional | Exports recorded playback diagnostics into the app’s logs folder. | App data export | Native export wrote a nonempty diagnostic file. PW also checked the returned path. |
| Advanced | Open log folder | Missing | Opens the logs directory via the OS. | App data path | Native opener depends on an installed handler. |
| Advanced | Reset appearance and background | Functional | Confirms resetting appearance preferences and deleting saved looks. | WebView local storage | PW store changes. |
| Advanced / Discord | Rich Presence on/off | Broken restoration/wire format | Applies saved settings before the native auto-connect task. Supports Unix IPC and Windows named pipes. | SQLite | Native connected to an isolated Discord IPC test server and persisted settings. PW and Rust protocol tests passed. Live Discord pending. |
| Advanced / Discord | Connection status | Broken | Reports actual disconnected, handshake failure, missing client or connected state. | Native state | Native reported the isolated IPC test server connection. Rust also verified acknowledgment. Live Discord pending. |
| Advanced / Discord | Display mode | Broken wire format | Current track, Minimal, Custom text, or Disabled. | SQLite | PW applies and restores. Live Discord required. |
| Advanced / Discord | Custom details | Broken wire format | Bounded custom text in Custom text mode. | SQLite | PW applies and restores. Live Discord required. |
| Advanced / Discord | Custom state | Broken wire format | Bounded custom state in Custom text mode. | SQLite | PW applies. Live Discord required. |
| Advanced / Discord | Show title | Broken wire format | Includes track title in current-track mode. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Show artist | Broken wire format | Includes artist in current-track mode. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Show album | Broken wire format | Includes album in current-track mode. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Show artwork | Broken wire format | Allows HTTPS album art when the artwork preference is enabled. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Show Noctane branding fallback | Broken wire format | Selects the app image asset when album artwork is absent. | SQLite | Rust wire path. Requires the registered Discord asset. |
| Advanced / Discord | Show timestamps while playing | Broken wire format | Sends playback timing when currently playing and duration is known. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Show playing/paused status | Broken wire format | Includes playing/paused text in activity state. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Prefer album artwork when available | Broken wire format | Allows album artwork to take precedence over branding when artwork is permitted. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Hide local files | Broken wire format | Suppresses local-track activity. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Hide YouTube tracks | Broken wire format | Suppresses YouTube Music activity. | SQLite | Rust wire path. Live Discord required. |
| Advanced / Discord | Save | Broken wire format | Saves settings and reports failures. | SQLite | PW and Rust typed persistence. |
| Advanced / Discord | Save and apply | Broken wire format | Saves settings and immediately requests acknowledged activity synchronization. | SQLite | Rust IPC acknowledgement. Live Discord required. |
| Advanced / Discord | Clear presence | Partial | Clears the current activity until the track changes or presence is applied again. | Runtime state | Rust verified the null-activity acknowledgment. Native private session also sent a clear to the isolated IPC test server. Live Discord pending. |
| Advanced / Discord | Preview | Partial | Shows mode, track filters, and privacy status from real app state. | Runtime state | PW private-session preview. |
| About | App version and credits | Functional readout | Displays Noctane’s version and runtime components. | Build metadata / static credit text | PW. |
| About | Check for updates | UI-only | Checks the project’s public stable GitHub release. The repo currently has no published release. | — | Native About checked the public endpoint. PW also verified the empty release result. |
| About | Terms of Service | UI-only | Displays unavailable until project terms are published. | — | Missing published terms. |
| About | Open-source licenses | UI-only | Shows links to upstream license notices for the major listed runtime components. | — | PW expands the list. |

Settings navigation and search by category were already functional. They remain local UI controls and do not write preferences.

## Original Rust failures

The fresh pre-edit baseline was **506 passed, 9 failed, 12 ignored**. All eight failures named in the prior report reproduced. A second ingestion test also failed intermittently. Their causes and corrections were:

| Failures | Cause | Correction |
| --- | --- | --- |
| Audio-cache schema creation, v5 cache migration, and preview-cache purge | Successful migration produced schema version 8. The tests still expected version 7. | Assert the current schema constant and keep the original migration and preservation checks. |
| Startup cache reconciliation after interruption | The count included a partial file without a corresponding database row. | Seed the interrupted row the test intends to quarantine and verify its persisted state. |
| Three cached-use enforcement tests | The fixtures requested a zero-byte quota. The app already rejects zero. | Use the smallest valid finite quota, which still forces eviction pressure against protected files. |
| Successful mock ingestion and intermittent transient-retry ingestion | A global test hook cancelled any ingest worker that reached the same promotion stage. | Scope the hook to the test’s intended ingest key. |

The full Rust suite passed after these corrections. See the final run results below.


## Final checks

| Check | Result |
| --- | --- |
| `npm run typecheck` | Passed. |
| `npx vitest run src` | 176 passed across 21 files. |
| `pnpm exec playwright test --reporter=list --workers=2` | 7 passed. The Settings specifications exercise all 13 tabs, saved UI state after reload, native command argument shapes, and failed writes. |
| `npm test` | 520 passed, 0 failed, 12 ignored. The same 12 opt-in tests were ignored in the baseline. |
| `npm run tauri build -- --no-bundle` | Optimized Linux executable built successfully at `src-tauri/target/release/noctane`. |
| Native desktop | Used the production Linux executable under Xvfb with Openbox, an isolated SQLite database and WebView profile, real mpv using a null audio sink, and isolated service fixtures. |
| Native playback | Observed real mpv play/pause, seek to 22.6 seconds in a 45-second track, previous/next, global shortcuts, and saved volume and processing options. The null sink does not verify physical sound output or exclusive-mode behavior. |
| Native provider and service coverage | YouTube Music made an actual catalog request. Supabase login/configuration, username change, restart restore and logout used a local Auth test server and the Linux Secret Service in an isolated session. Discord activity and privacy clear used a local Unix-socket test server. These fixtures verify local integration and do not establish production-service availability. |
| Windows/macOS | Runtime behavior was not verified. |

Primary implementation entry points are `src/views/SettingsView.tsx`, `src/store/settingsStore.ts`, `src/services/settingsApi.ts`, and `src-tauri/src/settings.rs`. Related changes are in the player, cache, catalog, credential, diagnostics, Discord and Supabase modules. Regression coverage lives in `tests/settings.spec.ts`, the affected frontend unit tests, and colocated Rust tests.
