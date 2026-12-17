import { create } from "zustand";
import { persist } from "zustand/middleware";

export type BackgroundMode = "fluid" | "glow" | "custom" | "plain";
export type AppTheme = "dark" | "light" | "system";
export type DesktopUiPreferences = {
  downloadsFolder: string | null;
  decimalMark: "system" | "point" | "comma";
  startupPage: "home" | "library" | "liked" | "search";
  interfaceSounds: boolean;
  trackNotifications: boolean;
  muteFullscreenNotifications: boolean;
  privateSession: boolean;
  shareListening: boolean;
  performanceOverlay: boolean;
  hardwareAcceleration: boolean;
  playlistNotifications: boolean;
};

const desktopDefaults: DesktopUiPreferences = {
  downloadsFolder: null,
  decimalMark: "system",
  startupPage: "home",
  interfaceSounds: false,
  trackNotifications: false,
  muteFullscreenNotifications: true,
  privateSession: false,
  shareListening: true,
  performanceOverlay: false,
  hardwareAcceleration: true,
  playlistNotifications: false,
};

export type AppPreferences = {
  theme: AppTheme;
  accent: string;
  density: "comfortable" | "compact";
  ambientGlow: boolean;
  reduceMotion: boolean;
  glassBlur: number;
  glassOpacity: number;
  backgroundMode: BackgroundMode;
  backgroundColors: [string, string, string];
  backgroundSpeed: number;
  backgroundBrightness: number;
  filmGrain: number;
  vignette: number;
  saturation: number;
  hueShift: number;
  savedLooks: Array<{ name: string; mode: BackgroundMode; colors: [string, string, string]; brightness: number; speed: number; effects?: Pick<AppPreferences, "filmGrain" | "vignette" | "saturation" | "hueShift"> }>;
};

export const selectionAccents = [
  { label: "Violet", color: "#A892FF" },
  { label: "Blue", color: "#6FA8FF" },
  { label: "Teal", color: "#5BC0BE" },
  { label: "Amber", color: "#F2B880" },
  { label: "Rose", color: "#E5989B" },
  { label: "Graphite", color: "#808088" },
  { label: "Silver", color: "#A1A1AA" },
  { label: "Platinum", color: "#CCCCD2" },
  { label: "White", color: "#F5F5F5" },
] as const;

const defaultBackgroundColors: AppPreferences["backgroundColors"] = ["#7B5CFF", "#C86DD7", "#3FA7FF"];

export function selectionAccent(color: string) {
  return selectionAccents.find((swatch) => swatch.color === color.toUpperCase()) ?? selectionAccents[0];
}

export function themeBackgroundColors(colors: AppPreferences["backgroundColors"]) {
  const palette = colors.join(",").toUpperCase();
  // Carry old factory colors into the new palette while retaining custom colors.
  return palette === "#202020,#333333,#474747" || palette === "#7B3A30,#72573D,#3F342B"
    ? defaultBackgroundColors
    : colors;
}

const defaults: AppPreferences = {
  theme: "dark",
  accent: selectionAccents[0].color,
  density: "comfortable",
  ambientGlow: true,
  reduceMotion: false,
  glassBlur: 28,
  glassOpacity: 6,
  backgroundMode: "glow",
  backgroundColors: defaultBackgroundColors,
  backgroundSpeed: 50,
  backgroundBrightness: 70,
  filmGrain: 0,
  vignette: 0,
  saturation: 50,
  hueShift: 50,
  savedLooks: [],
};

interface SettingsState extends AppPreferences, DesktopUiPreferences {
  setPreference: <K extends keyof (AppPreferences & DesktopUiPreferences)>(key: K, value: SettingsState[K]) => void;
  resetPreferences: () => void;
  saveCurrentLook: (name: string) => void;
  applyLook: (index: number) => void;
}

export const useSettingsStore = create<SettingsState>()(persist((set, get) => ({
  ...defaults,
  ...desktopDefaults,
  setPreference: (key, value) => set({ [key]: value } as Pick<SettingsState, typeof key>),
  resetPreferences: () => set(defaults),
  saveCurrentLook: (name) => set((state) => ({
    savedLooks: [...state.savedLooks, {
      name,
      mode: state.backgroundMode,
      colors: [...state.backgroundColors] as [string, string, string],
      brightness: state.backgroundBrightness,
      speed: state.backgroundSpeed,
      effects: { filmGrain: state.filmGrain, vignette: state.vignette, saturation: state.saturation, hueShift: state.hueShift },
    }],
  })),
  applyLook: (index) => {
    const look = get().savedLooks[index];
    if (look) set({ backgroundMode: look.mode, backgroundColors: look.colors, backgroundBrightness: look.brightness, backgroundSpeed: look.speed, ...look.effects });
  },
}), { name: "noctane.settings", partialize: (state) => {
  const { setPreference: _setPreference, resetPreferences: _resetPreferences, saveCurrentLook: _saveCurrentLook, applyLook: _applyLook, ...preferences } = state;
  return preferences;
} }));

