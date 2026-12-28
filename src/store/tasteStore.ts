import { create } from "zustand";
import { emptyTaste, parseTaste, seedFor, type Taste } from "@/playback/taste";
import { settingsApi } from "@/services/settingsApi";
import { errorMessage } from "@/services/libraryApi";
import { toast } from "@/services/toast";
import { useListeningHistoryStore } from "./listeningHistoryStore";

export const PENDING_TASTE = "noctane.pending-taste";
const IMPORTED_HISTORY = "noctane.taste-history-imported";
let pendingOwner: string | null = null;

export function offerTasteSetup(id: string | null) {
  if (!id) return;
  pendingOwner = "account:" + id;
  try { localStorage.setItem(PENDING_TASTE, pendingOwner); }
  catch { /* An unavailable web store must not interrupt authentication. */ }
}

interface TasteState {
  owner: string;
  profile: Taste;
  status: "loading" | "onboarding" | "ready" | "error";
  revision: number;
  open: (owner: string) => Promise<void>;
  save: (patch: Partial<Taste>, refresh?: boolean) => Promise<boolean>;
}

function deviceActivity(): Taste["activity"] {
  const { feedback, plays, tracks } = useListeningHistoryStore.getState();
  const recent = new Map(tracks.map((track) => [track.id, seedFor(track)]));
  const activity: Taste["activity"] = feedback.map(({ id, artistName, genre, completions, skips }) => {
    const seed = recent.get(id);
    return {
      id, title: "", artist: { name: artistName ?? "" }, genre, ...seed,
      plays: Math.max(completions, (plays[id] ?? 0) - skips), completions, skips, queued: 0,
    };
  });
  for (const [id, seed] of recent) {
    if (plays[id] > 1 && !activity.some((a) => a.id === id)) {
      activity.push({ ...seed, plays: plays[id], completions: 0, skips: 0, queued: 0 });
    }
  }
  return activity;
}

let pending = Promise.resolve();
let generation = 0;

export const useTasteStore = create<TasteState>((set, get) => ({
  owner: "", profile: emptyTaste(), status: "loading", revision: 0,
  open: async (owner) => {
    const request = ++generation;
    set({ owner, status: "loading", profile: emptyTaste() });
    try {
      await pending;
      if (request !== generation) return;
      const data = await settingsApi.musicTaste(owner);
      if (request !== generation) return;
      const setup = pendingOwner === owner || localStorage.getItem(PENDING_TASTE) === owner;
      const profile = data != null ? parseTaste(data) : emptyTaste();
      // Import pre-upgrade, device-wide history once. Never copy it into a new account.
      if (!localStorage.getItem(IMPORTED_HISTORY)) {
        if (data == null && !setup) {
          profile.activity = deviceActivity();
          if (profile.activity.length) await settingsApi.saveMusicTaste(owner, profile);
        }
        localStorage.setItem(IMPORTED_HISTORY, "1");
        if (request !== generation) return;
      }
      if (setup && data != null) {
        pendingOwner = null;
        localStorage.removeItem(PENDING_TASTE);
      }
      set(({ revision }) => ({ profile, status: setup && data == null ? "onboarding" : "ready", revision: revision + 1 }));
    } catch (error) {
      if (request !== generation) return;
      set({ status: "error" });
      toast("Could not load music taste. " + errorMessage(error), "error");
    }
  },
  save: async (patch, refresh = true) => {
    const { owner, status, profile: before } = get();
    if (status !== "ready" && status !== "onboarding") return false;
    const profile = { ...before, ...patch };
    const request = generation;
    // Serialize writes so a playback event cannot overwrite a more recent edit.
    const write = pending.then(() => settingsApi.saveMusicTaste(owner, profile));
    pending = write.catch(() => {});
    set({ profile });
    try {
      await write;
      if (request !== generation) return false;
      if (status === "onboarding") {
        pendingOwner = null;
        localStorage.removeItem(PENDING_TASTE);
      }
      if (refresh) set(({ revision }) => ({ status: "ready", revision: revision + 1 }));
      return true;
    } catch (error) {
      if (request === generation) {
        if (get().profile === profile) set({ profile: before });
        toast("Could not save music taste. " + errorMessage(error), "error");
      }
      return false;
    }
  },
}));
