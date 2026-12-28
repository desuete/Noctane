import { invoke } from "@tauri-apps/api/core";

export interface WindowPreferences {
  startMinimized: boolean;
  showTray: boolean;
  closeAction: "quit" | "minimize" | "tray";
  mediaKeys: boolean;
  globalShortcuts: boolean;
}

export interface DesktopPreferences {
  window: WindowPreferences;
  autostart: boolean | null;
  shortcutsAvailable: boolean;
  errors: string[];
}

export type AudioQuality = "bestAvailable" | "dataSaver";

export interface AudioPreferences {
  crossfadeSeconds: number;
  quality: AudioQuality;
  gapless: boolean;
  normalize: boolean;
  skipSilence: boolean;
  outputDevice: string;
  bufferMs: number;
  exclusive: boolean;
  equalizer: "flat" | "bass" | "treble";
}

export interface DiagnosticsPreferences {
  performanceLog: boolean;
  artworkLog: boolean;
  developerMode: boolean;
  logLevel: "errors" | "standard" | "verbose";
}

export const RELEASES_PAGE = "https://github.com/xlow12345/noctane-player-project/releases";

export const settingsApi = {
  musicTaste: (owner: string) => invoke<unknown>("settings_music_taste", { owner }),
  saveMusicTaste: (owner: string, profile: object) => invoke<void>("settings_set_music_taste", { owner, profile }),
  folders: () => invoke<string[] | null>("settings_library_folders"),
  saveFolders: (paths: string[], migrate = false) => invoke<string[]>("settings_set_library_folders", { paths, migrate }),
  desktop: () => invoke<DesktopPreferences>("settings_desktop"),
  saveWindow: (patch: Partial<WindowPreferences>) => invoke<DesktopPreferences>("settings_set_window", { patch }),
  autostart: (enabled: boolean) => invoke<boolean>("settings_set_autostart", { enabled }),
  audio: () => invoke<AudioPreferences>("settings_audio"),
  audioCapabilities: () => invoke<{ crossfade: boolean; youtubeDataSaver: boolean }>("player_audio_capabilities"),
  audioDevices: () => invoke<{ name: string; description: string }[]>("settings_audio_devices"),
  saveAudio: (patch: Partial<AudioPreferences>) => invoke<AudioPreferences>("settings_set_audio", { patch }),
  checkUpdates: () => invoke<{ installed: string; latest: string | null; updateAvailable: boolean }>("settings_check_updates"),
  diagnostics: () => invoke<DiagnosticsPreferences>("settings_diagnostics"),
  saveDiagnostics: (settings: DiagnosticsPreferences) => invoke<DiagnosticsPreferences>("settings_set_diagnostics", { settings }),
  notifyTrack: (title: string, artist: string, suppressFullscreen: boolean) =>
    invoke<void>("settings_track_notification", { title, artist, suppressFullscreen }),
};
