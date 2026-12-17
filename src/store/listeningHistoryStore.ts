import { create } from "zustand";
import { persist } from "zustand/middleware";
import type { PlayerTrack } from "@/playback/types";

type ListeningHistory = {
  tracks: PlayerTrack[];
  record: (track: PlayerTrack) => void;
  clear: () => void;
};

export const useListeningHistoryStore = create<ListeningHistory>()(persist((set) => ({
  tracks: [],
  record: (track) => set(({ tracks }) => ({ tracks: [track, ...tracks.filter((item) => item.id !== track.id)].slice(0, 6) })),
  clear: () => set({ tracks: [] }),
}), {
  name: "noctane.listening-history",
  partialize: ({ tracks }) => ({ tracks }),
}));
