import type { EntityRef } from "@/types/catalog";
import { trackArtistCredits } from "@/utils/trackArtists";
import type { PlayerTrack } from "./types";

export const normalize = (s?: string | null) => (s ?? "").normalize("NFKC").toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").trim();
export const artistKey = (name?: string | null) => {
  const key = normalize(name);
  return key === "unknown artist" || key === "various artists" || key === "unknown" ? "" : key;
};
export const genreNames = (s?: string | null) => (s ?? "").split(/[,;/|]/).map((g) => g.trim())
  .filter((g) => !["", "unknown", "other"].includes(normalize(g)));
export const genres = (s?: string | null) => genreNames(s).map(normalize);

export interface TasteArtist {
  name: string;
  ref?: EntityRef;
  image?: string | null;
}

type Direction = -1 | 0 | 1;
export interface Preferences {
  artists: TasteArtist[];
  genres: string[];
  focus: string[];
  discovery: Direction;
  era: Direction;
  sound: Direction;
  reach: Direction;
}

// Keep catalog references for radio, never playback URLs or local file paths.
export interface Seed {
  id: string;
  title: string;
  artist: TasteArtist;
  genre?: string | null;
  album?: string | null;
  radio?: EntityRef;
}

export type Activity = Seed & {
  plays: number;
  completions: number;
  skips: number;
  queued: number;
  collection?: "album" | "playlist";
};

export interface Taste {
  preferences: Preferences;
  activity: Activity[];
  more: Seed[];
  hidden: string[];
  fewer: string[];
  avoid: string[];
  seen: string[];
}

export function emptyTaste(): Taste {
  return {
    preferences: { artists: [], genres: [], focus: [], discovery: 0, era: 0, sound: 0, reach: 0 },
    activity: [], more: [], hidden: [], fewer: [], avoid: [], seen: [],
  };
}

export function artistFor(track: PlayerTrack): TasteArtist {
  if (track.source.kind === "local") return { name: track.artistName ?? "" };
  const { artistRoute } = track;
  const credit = trackArtistCredits(track)[0];
  const ref = credit.artistRef ?? (artistRoute?.page === "catalogArtist"
    ? { provider: artistRoute.provider, id: artistRoute.id } : undefined);
  // YouTube's flex_artist_name falls back to the title on uncredited video rows, including cached pages.
  if (!ref && !track.artistCredits?.length && track.source.provider === "youtubemusic" && track.artistName === track.title) {
    return { name: "" };
  }
  return { name: credit.text, ref };
}

export function seedFor(track: PlayerTrack): Seed {
  const { id, title, source, genre, albumTitle } = track;
  return {
    id, title, genre, album: albumTitle, artist: artistFor(track),
    radio: source.kind === "catalog" ? { provider: source.provider, id: source.providerId } : undefined,
  };
}

export function learn(activity: Activity[], tracks: PlayerTrack[], event: "completed" | "skipped" | "played" | "queued",
  collection?: Activity["collection"]): Activity[] {
  const previous = new Map(activity.map((a) => [a.id, a]));
  const updates = tracks.slice(0, 40).map((track) => {
    const old = previous.get(track.id);
    previous.delete(track.id);
    const completed = Number(event === "completed");
    return {
      ...seedFor(track),
      plays: (old?.plays ?? 0) + Number(event === "played") + completed,
      completions: (old?.completions ?? 0) + completed,
      skips: Math.max(0, (old?.skips ?? 0) + Number(event === "skipped") - completed),
      queued: (old?.queued ?? 0) + Number(event === "queued"),
      collection: collection ?? old?.collection,
    };
  });
  return [...updates, ...previous.values()].slice(0, 300);
}

export function parseTaste(value: unknown): Taste {
  const t = value as Taste;
  const p = t?.preferences;
  const strings = (list: unknown) => Array.isArray(list) && list.every((s) => typeof s === "string");
  const validRef = (ref?: EntityRef) => !ref || (["youtubemusic", "soundcloud", "massive"].includes(ref.provider)
    && typeof ref.id === "string" && !!ref.id);
  const artist = (a: TasteArtist) => typeof a?.name === "string" && validRef(a.ref) && (a.image == null || typeof a.image === "string");
  const seed = (s: Seed) => typeof s?.id === "string" && typeof s.title === "string" && artist(s.artist)
    && (s.genre == null || typeof s.genre === "string") && (s.album == null || typeof s.album === "string") && validRef(s.radio);
  if (!p || ![p.focus, p.genres, t.hidden, t.fewer, t.avoid, t.seen].every(strings)
    || ![p.discovery, p.era, p.sound, p.reach].every((n) => [-1, 0, 1].includes(n))
    || !Array.isArray(p.artists) || !p.artists.every(artist) || !Array.isArray(t.more) || !t.more.every(seed)
    || !Array.isArray(t.activity) || !t.activity.every((s) => seed(s) &&
      [s.plays, s.skips, s.queued, s.completions].every((n) => Number.isSafeInteger(n) && n >= 0))) {
    throw new Error("Could not read the music taste profile.");
  }
  return t;
}
