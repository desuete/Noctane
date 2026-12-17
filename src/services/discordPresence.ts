import { useSettingsStore } from "@/store/settingsStore";
import { discordApi } from "@/services/discordApi";
import { currentTrack, usePlayerStore, useProgressStore } from "@/store/playerStore";
import { DEFAULT_DISCORD_SETTINGS, type DiscordSettings } from "@/types/catalog";

let settings: DiscordSettings = DEFAULT_DISCORD_SETTINGS;
let connectionStatus: "connected" | "not_running" | "failed" | "disconnected" = "disconnected";
let lastKey = "";
let lastSentAt = 0;
let clearingTrack: string | null = null;
let syncTask = Promise.resolve();
let requested = 0;
let lastConnectionStatus: string | null = null;

export function setDiscordSettings(next: DiscordSettings, apply = true) {
  settings = next;
  lastKey = "";
  if (apply) {
    clearingTrack = null;
    void syncDiscordPresence(true).catch(() => undefined);
  }
}

export function setConnectionStatus(status: "connected" | "not_running" | "failed" | "disconnected") {
  connectionStatus = status;
}

export function getConnectionStatus() {
  return connectionStatus;
}

function trackIsHidden(track: ReturnType<typeof currentTrack>) {
  if (!track) return false;
  if (settings.hideLocalFiles && track.source.kind === "local") return true;
  if (settings.hideYoutubeMusic && track.source.kind === "catalog" && track.source.provider === "youtubemusic") {
    return true;
  }
  return false;
}

export function discordText(value: string) {
  return Array.from(value.replace(/[\x00-\x1f\x7f]/g, " ")).slice(0, 128).join("");
}

function buildActivity() {
  const { privateSession, shareListening } = useSettingsStore.getState();
  if (privateSession || !shareListening) return null;
  if (clearingTrack && clearingTrack === currentTrack(usePlayerStore.getState())?.id) return null;
  clearingTrack = null;
  if (!settings.enabled || settings.displayMode === "disabled") return null;

  const player = usePlayerStore.getState();
  const track = currentTrack(player);
  if (!track || player.status === "idle" || trackIsHidden(track)) return null;

  if (settings.displayMode === "minimal") {
    return {
      details: settings.showStatus ? (player.status === "paused" ? "Paused in Noctane" : "Listening in Noctane") : "Noctane",
      assets: settings.showNoctaneLogo || settings.useNoctaneBranding ? { large_image: "noctane", large_text: "Noctane" } : undefined,
    };
  }

  if (settings.displayMode === "custom_text") {
    return {
      details: settings.customDetails || "Listening in Noctane",
      state: settings.customState || undefined,
      assets: settings.showNoctaneLogo || settings.useNoctaneBranding ? { large_image: "noctane", large_text: "Noctane" } : undefined,
    };
  }

  const details = settings.showTitle ? discordText(track.title) : "Listening in Noctane";
  const parts: string[] = [];
  if (settings.showArtist && track.artistName) parts.push(track.artistName);
  if (settings.showAlbum && track.albumTitle) parts.push(track.albumTitle);
  if (settings.showStatus) parts.push(player.status === "paused" ? "Paused" : "Playing");
  const state = discordText(parts.join(" • ")) || undefined;

  let timestamps: { start: number; end: number } | undefined;
  if (settings.showTimestamps && player.status === "playing") {
    const { positionMs, durationMs } = useProgressStore.getState();
    if (durationMs > 0) {
      const now = Math.floor(Date.now() / 1000);
      const start = now - Math.floor(positionMs / 1000);
      timestamps = { start, end: start + Math.floor(durationMs / 1000) };
    }
  }

  const assets: Record<string, string> = {};
  if (settings.showArtwork && settings.useAlbumArtwork && track.artworkSrc?.startsWith("https://")) {
    assets.large_image = track.artworkSrc;
    if (track.albumTitle) assets.large_text = discordText(track.albumTitle);
  }
  if (settings.showNoctaneLogo || settings.useNoctaneBranding) {
    if (!assets.large_image) assets.large_image = "noctane";
    assets.large_text = assets.large_text || "Noctane";
  }

  return {
    type: 2,
    details,
    state,
    timestamps,
    assets: Object.keys(assets).length ? assets : undefined,
  };
}

export function syncDiscordPresence(force = false): Promise<void> {
  const activity = buildActivity();
  const key = JSON.stringify({ enabled: settings.enabled, mode: settings.displayMode, activity });
  const now = Date.now();
  if (!force && (key === lastKey || now - lastSentAt < 1200)) return Promise.resolve();
  lastKey = key;
  lastSentAt = now;
  const version = ++requested;
  const job = syncTask.then(async () => {
    if (version !== requested) return;
    if (activity) await discordApi.updatePresence(activity);
    else await discordApi.clearPresence();
  });
  syncTask = job.catch(() => {
    if (version === requested) lastKey = "";
  });
  return force ? job : syncTask;
}

export async function clearDiscordActivity() {
  clearingTrack = currentTrack(usePlayerStore.getState())?.id ?? null;
  await syncDiscordPresence(true);
}

export async function refreshConnectionStatus(): Promise<"connected" | "not_running" | "failed" | "disconnected"> {
  try {
    const status = await discordApi.getStatus();
    const mapped = status === "Connected" ? "connected"
      : status === "DiscordNotRunning" ? "not_running"
      : status === "ConnectionFailed" ? "failed"
      : "disconnected";
    connectionStatus = mapped;
    return mapped;
  } catch {
    connectionStatus = "failed";
    return "failed";
  }
}

let started = false;
export function startDiscordPresenceSync() {
  if (started) return;
  started = true;
  setInterval(() => {
    if (!settings.enabled || settings.displayMode === "disabled") return;
    void refreshConnectionStatus().then((status) => {
      if (status === "connected" && lastConnectionStatus !== status) {
        void syncDiscordPresence(true).catch(() => undefined);
      }
      lastConnectionStatus = status;
    });
  }, 5000);
  usePlayerStore.subscribe(() => void syncDiscordPresence());
  useProgressStore.subscribe(() => void syncDiscordPresence());
  useSettingsStore.subscribe((settings, previous) => {
    if (settings.privateSession !== previous.privateSession || settings.shareListening !== previous.shareListening) void syncDiscordPresence(true).catch(() => undefined);
  });
}