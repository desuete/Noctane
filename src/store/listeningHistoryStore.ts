import { create } from "zustand";
import { persist } from "zustand/middleware";
import type { PlayerTrack } from "@/playback/types";

type Outcome = "completed" | "skipped" | "played";
type Feedback = Pick<PlayerTrack, "id" | "artistName" | "genre"> & {
  completions: number;
  skips: number;
};

type ListeningHistory = {
  feedback: Feedback[];
  session: { track: PlayerTrack; outcome: Outcome }[];
  finish: (track: PlayerTrack, outcome: Outcome) => void;
  tracks: PlayerTrack[];
  plays: Record<string, number>;
  record: (track: PlayerTrack) => void;
  clear: () => void;
};

export const useListeningHistoryStore = create<ListeningHistory>()(persist((set) => ({
  tracks: [],
  plays: {},
  feedback: [],
  session: [],
  finish: (track, outcome) => set(({ feedback, session }) => {
    const { id, artistName, genre } = track;
    const previous = feedback.find((entry) => entry.id === id);
    const entry = {
      id, artistName, genre,
      completions: (previous?.completions ?? 0) + Number(outcome === "completed"),
      skips: Math.max(0, (previous?.skips ?? 0) + Number(outcome === "skipped") - Number(outcome === "completed")),
    };
    return {
      feedback: [entry, ...feedback.filter((item) => item.id !== id)].slice(0, 300),
      session: [{ track, outcome }, ...session].slice(0, 40),
    };
  }),
  record: (track) => set(({ tracks, plays }) => {
    const previous = tracks.find((item) => item.id === track.id);
    const next = tracks.filter((item) => item.id !== track.id);
    const counts = { ...plays, [track.id]: (plays[track.id] ?? (previous ? 1 : 0)) + 1 };
    if (next.length >= 24) delete counts[next.pop()!.id];
    next.unshift({ ...track, durationMs: track.durationMs || previous?.durationMs || 0 });
    return { tracks: next, plays: counts };
  }),
  clear: () => set({ tracks: [], plays: {}, feedback: [], session: [] }),
}), {
  name: "noctane.listening-history",
  partialize: ({ tracks, plays, feedback }) => ({ tracks, plays, feedback }),
}));
