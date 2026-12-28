import { invoke } from "@tauri-apps/api/core";
import type { PlayerTrack } from "@/playback/types";

type TimedText = { id: string; text: string; startMs: number; endMs: number };

export interface UnifiedLyrics {
  fingerprint: {
    schemaVersion: number;
    isrc: string | null;
    titleNormalized: string;
    artistNormalized: string | null;
    albumNormalized: string | null;
    durationMs: number | null;
    version: string | null;
  };
  provider: string;
  providerTrackId: string | null;
  syncLevel: "none" | "line" | "word" | "syllable";
  matchConfidence: "exactIsrc" | "fullSignature" | "titleArtistDuration" | "titleArtist" | "unknown";
  matchingMethod: string;
  plain: string | null;
  lines: {
    id: string;
    text: string;
    startMs: number;
    endMs: number | null;
    words: (TimedText & { syllables: TimedText[] })[];
  }[];
  instrumental: boolean;
  language: string | null;
  attribution: string | null;
  fetchedAt: number;
  ttlSeconds: number | null;
}

export function lyricsMetadata(track: PlayerTrack) {
  return {
    title: track.title,
    artist: track.artistName,
    album: track.albumTitle,
    durationMs: Number.isSafeInteger(track.durationMs) && track.durationMs > 0 ? track.durationMs : null,
    isrc: track.isrc ?? null,
    version: null,
  };
}

export function getLyrics(metadata: ReturnType<typeof lyricsMetadata>) {
  return invoke<UnifiedLyrics | null>("lyrics_get", { metadata });
}
