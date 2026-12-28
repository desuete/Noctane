import { create } from "zustand";
import type { PlayerTrack } from "@/playback/types";
import { catalogApi } from "@/services/catalogApi";
import { discordApi } from "@/services/discordApi";
import { errorMessage } from "@/services/libraryApi";
import { RELEASES_PAGE, settingsApi } from "@/services/settingsApi";
import { currentTrack, usePlayerStore, useProgressStore, type PlayerStatus } from "@/store/playerStore";
import { useSettingsStore } from "@/store/settingsStore";
import { DEFAULT_DISCORD_SETTINGS, type DiscordSettings } from "@/types/catalog";

function text(value: string | null, suffix = "") {
  const clean = value?.replace(/[\x00-\x1f\x7f]/g, " ").trim() ?? "";
  return Array.from(clean).slice(0, 128 - suffix.length).join("") + suffix;
}

function publicImage(value?: string | null) {
  if (!value || !value.startsWith("https://") || value.length > 512) return;
  try {
    const url = new URL(value);
    if (url.username || url.password || !url.hostname.includes(".") || /^(\d+\.)+\d+$/.test(url.hostname)
      || /\.(local|localhost)$/.test(url.hostname) || /[?&](token|key|signature|auth|x-amz-\w+)=/i.test(url.search)) return;
    return url.href;
  } catch { return; }
}

type Extras = { photo?: string; listenUrl?: string; downloadUrl?: string };

export function buildDiscordActivity(settings: DiscordSettings, track: PlayerTrack, paused: boolean,
  startMs: number, durationMs: number, extras: Extras = {}) {
  const current = settings.displayMode === "current_track";
  const minimal = settings.displayMode === "minimal";
  const title = current && settings.showTitle ? text(track.title) : "";
  const artist = current && settings.showArtist ? text(track.artistName) : "";
  const album = current && settings.showAlbum ? text(track.albumTitle) : "";
  const albumStatus = settings.statusLine === "album" && !!album;
  const titleStatus = settings.statusLine === "track" && !!title;
  let details = title || "Listening in Noctane";
  let state = artist;
  if (albumStatus) {
    details = text([title, artist].filter(Boolean).join(" • ")) || details;
    state = album;
  } else if (minimal) {
    details = settings.showStatus ? "Listening in Noctane" : "Noctane";
  } else if (!current) {
    details = text(settings.customDetails) || details;
    state = text(settings.customState);
  }
  if (paused) state = state ? text(state, " (Paused)") : "Paused";

  const art = current && settings.showArtwork && settings.useAlbumArtwork && publicImage(track.artworkSrc);
  const large = art || (settings.showNoctaneLogo || settings.useNoctaneBranding ? "noctane" : undefined);
  const photo = artist && settings.showArtistBadge ? publicImage(extras.photo) : undefined;
  const assets = large || photo ? {
    large_image: large,
    large_text: large ? (art && album || "Noctane") : undefined,
    small_image: photo,
    small_text: photo ? artist : undefined,
  } : undefined;
  const start = Math.floor(startMs / 1000);
  const timestamps = current && !paused && settings.showTimestamps && durationMs > 0
    ? { start, end: start + Math.max(1, Math.round(durationMs / 1000)) } : undefined;
  const buttons = [];
  if (current && settings.listenButton && extras.listenUrl) buttons.push({ label: "Listen on Noctane", url: extras.listenUrl });
  if (settings.downloadButton && extras.downloadUrl) buttons.push({ label: "Download Noctane", url: extras.downloadUrl });

  return {
    type: 2,
    // Discord can use the application name (0), state (1) or details (2) as the header.
    status_display_type: !current ? 0 : titleStatus || (!artist && !albumStatus) ? 2 : 1,
    details, state: state || undefined, assets, timestamps, buttons: buttons.length ? buttons : undefined,
  };
}

type Activity = ReturnType<typeof buildDiscordActivity>;
export const useDiscordPresence = create<{
  settings: DiscordSettings | null;
  activity: Activity | null;
  cleared: boolean;
  saving: boolean;
  error: string | null;
}>(() => ({ settings: null, activity: null, cleared: false, saving: false, error: null }));

let saved = DEFAULT_DISCORD_SETTINGS;
let writes = Promise.resolve();
let pending = Promise.resolve();
let lastKey = "null";
let startMs = 0;
let artistKey = "";
let photo: string | undefined;
let hasRelease: boolean | undefined;
let releaseCheckPending = false;

export async function loadDiscordSettings() {
  try {
    saved = { ...DEFAULT_DISCORD_SETTINGS, ...await discordApi.getSettings() };
    useDiscordPresence.setState({ settings: saved, error: null });
    sync();
  } catch (error) {
    useDiscordPresence.setState({ error: errorMessage(error) });
  }
}

export function saveDiscordSettings(patch: Partial<DiscordSettings>) {
  const next = { ...useDiscordPresence.getState().settings!, ...patch };
  useDiscordPresence.setState({ settings: next, saving: true, error: null });
  writes = writes.then(async () => {
    if (next !== useDiscordPresence.getState().settings) return;
    try {
      await discordApi.setSettings(next);
      saved = next;
      // Rust clears the activity on disable, even if a newer save is already queued.
      if (!saved.enabled || saved.displayMode === "disabled") lastKey = "";
      if (next !== useDiscordPresence.getState().settings) return;
      useDiscordPresence.setState({ saving: false, cleared: false });
      sync();
    } catch (error) {
      if (next === useDiscordPresence.getState().settings) {
        useDiscordPresence.setState({ settings: saved, saving: false, error: errorMessage(error) });
        sync();
      }
    }
  });
  return writes;
}

function visible(track: PlayerTrack | null, status: PlayerStatus): track is PlayerTrack {
  const { privateSession, shareListening } = useSettingsStore.getState();
  if (!track || !saved.enabled || saved.displayMode === "disabled" || privateSession || !shareListening
    || useDiscordPresence.getState().cleared || usePlayerStore.getState().finished) return false;
  if (status !== "playing" && !(status === "paused" && saved.showWhenPaused)) return false;
  return track.source.kind === "local" ? !saved.hideLocalFiles
    : !(saved.hideYoutubeMusic && track.source.provider === "youtubemusic");
}

function extras(track: PlayerTrack): Extras {
  const route = track.artistRoute;
  if (saved.displayMode === "current_track" && saved.showArtistBadge && saved.showArtist && route?.page === "catalogArtist") {
    const key = route.provider + ":" + route.id;
    if (artistKey !== key) {
      artistKey = key;
      photo = undefined;
      void catalogApi.artist(route.provider, route.id).then(({ data }) => {
        if (key !== artistKey) return;
        photo = publicImage(data.artist.imageUrl);
        if (photo) sync();
      }).catch(() => undefined);
    }
  } else {
    artistKey = "";
    photo = undefined;
  }
  if (saved.downloadButton && hasRelease === undefined && !releaseCheckPending) {
    releaseCheckPending = true;
    void settingsApi.checkUpdates().then(({ latest }) => {
      hasRelease = !!latest;
      if (hasRelease) sync();
    }).catch(() => undefined).finally(() => { releaseCheckPending = false; });
  }
  // Noctane handles authentication callbacks only. Provider and local file URLs cannot open a track in Noctane.
  return { photo, downloadUrl: hasRelease ? RELEASES_PAGE : undefined };
}

function sync() {
  const player = usePlayerStore.getState();
  const track = currentTrack(player);
  let activity: Activity | null = null;
  if (visible(track, player.status)) {
    const { positionMs, durationMs } = useProgressStore.getState();
    const estimate = Date.now() - Math.max(0, positionMs);
    if (!useDiscordPresence.getState().activity?.timestamps || Math.abs(estimate - startMs) >= 1000) startMs = estimate;
    activity = buildDiscordActivity(saved, track, player.status === "paused", startMs, durationMs || track.durationMs, extras(track));
  }
  const key = JSON.stringify(activity);
  if (lastKey === key) return pending;
  lastKey = key;
  useDiscordPresence.setState({ activity });
  pending = pending.then(async () => {
    if (useDiscordPresence.getState().activity !== activity) return;
    if (activity) await discordApi.updatePresence(activity);
    else await discordApi.clearPresence();
  }).catch((error) => {
    if (lastKey !== key) return;
    lastKey = "";
    useDiscordPresence.setState({ error: errorMessage(error) });
  });
  return pending;
}

export function setPresenceCleared(cleared: boolean) {
  useDiscordPresence.setState({ cleared, error: null });
  return sync();
}

export function startDiscordPresenceSync() {
  void loadDiscordSettings();
  let timer: ReturnType<typeof setTimeout> | undefined;
  function schedule(delay: number) {
    clearTimeout(timer);
    timer = setTimeout(() => {
      timer = undefined;
      void sync();
    }, delay);
  }
  const playback = usePlayerStore.subscribe((player, before) => {
    const track = currentTrack(player);
    if (track === currentTrack(before) && player.status === before.status && player.finished === before.finished) return;
    startMs = 0;
    if (track?.id !== currentTrack(before)?.id) useDiscordPresence.setState({ cleared: false });
    // Let a quick queue transition replace its predecessor in a single frame.
    schedule(player.status === "loading" ? 350 : 0);
  });
  const progress = useProgressStore.subscribe(({ durationMs, positionMs }, before) => {
    if (timer !== undefined || !saved.showTimestamps || saved.displayMode !== "current_track") return;
    const player = usePlayerStore.getState();
    if (player.status !== "playing" || !visible(currentTrack(player), player.status)) return;
    if (durationMs === before.durationMs && Math.abs(Date.now() - positionMs - startMs) < 1000) return;
    schedule(120);
  });
  const privacy = useSettingsStore.subscribe((state, before) => {
    if (state.privateSession !== before.privateSession || state.shareListening !== before.shareListening) void sync();
  });
  return () => { clearTimeout(timer); playback(); progress(); privacy(); };
}
