import { useCatalogLikes } from "@/components/library/LikeIndicator";
import { catalogApi } from "@/services/catalogApi";
import { detailCache } from "@/services/detailCache";
import { useLibraryStore } from "@/store/libraryStore";
import { useListeningHistoryStore } from "@/store/listeningHistoryStore";
import { useRatingStore } from "@/store/ratingStore";
import { useTasteStore } from "@/store/tasteStore";
import { artistFor, artistKey, genres, normalize } from "./taste";
import type { CatalogTrack, EntityRef } from "@/types/catalog";
import { albumTracks, fromCatalog, fromLocal } from "./sources";
import type { PlaybackContext, PlayerTrack } from "./types";

export interface Recommendation {
  track: PlayerTrack;
  reason: string;
}

interface Request {
  current: PlayerTrack;
  tail: PlayerTrack;
  continuingRadio: boolean;
  original: PlayerTrack[];
  context: PlaybackContext | null;
  exclude: Set<string>;
  limit: number;
  round: number;
  signal: AbortSignal;
}

const weights = {
  radio: 42, related: 43, genre: 36, artist: 25, album: 12, tempo: 7,
  like: 8, discovery: 5, recent: 32, skip: 24, consecutive: 36, repeatedArtist: 14,
  minScore: 16, artistCap: 2, corroboration: 6,
};

export function recordingKeys(track: PlayerTrack): string[] {
  const keys = [track.id];
  if (track.isrc) keys.push("isrc:" + track.isrc.replace(/-/g, "").toUpperCase());
  if (track.musicbrainzId) keys.push("mb:" + track.musicbrainzId);
  const title = normalize(track.title.replace(/\s*[(\[](?:(?:official )?(?:music video|video|audio)|(?:\d{4} )?remaster(?:ed)?(?: \d{4})?)[)\]]/gi, ""));
  const { name, ref } = artistFor(track);
  const artist = artistKey(name);
  if (artist && title) keys.push(`song:${artist}:${title}`);
  // Search and radio can credit the same recording under different display names.
  if (ref && title) keys.push(`credit:${ref.provider}:${ref.id}:${title}`);
  return keys;
}

const inFlight = new Map<string, Promise<unknown>>();

export function lookup<T>(key: string, fetch: () => Promise<T>): Promise<T> {
  const cached = detailCache.get<T>(key);
  if (cached) return Promise.resolve(cached);
  const existing = inFlight.get(key);
  if (existing) return existing as Promise<T>;
  // Tauri invokes cannot be interrupted after dispatch. Bound their lifetime here.
  let timer: ReturnType<typeof setTimeout>;
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error("Catalog request timed out")), 6000);
  });
  const result = Promise.race([Promise.resolve().then(fetch), timeout]).then((data) => {
    detailCache.set(key, data);
    return data;
  }).finally(() => {
    clearTimeout(timer);
    inFlight.delete(key);
  });
  inFlight.set(key, result);
  return result;
}

export function artistPage({ provider, id }: EntityRef) {
  return lookup(`artist:${provider}:${id}`, async () => (await catalogApi.artist(provider, id)).data);
}

function release({ provider, id }: EntityRef) {
  return lookup(`album:${provider}:${id}`, async () => (await catalogApi.album(provider, id)).data);
}

type Candidate = Recommendation & { score: number; artist: string; keys: string[] };

function catalogSources(request: Request, online: PlayerTrack[],
  offer: (track: PlayerTrack | null, strength: number, reason: string) => void,
) {
  const requests: Promise<void>[] = [];
  if (!online.length) return requests;
  function source(promise: Promise<CatalogTrack[]>, strength: number, reason: string) {
    requests.push(promise.then((tracks) => {
      if (signal.aborted) return;
      tracks.forEach((track, i) => offer(fromCatalog(track), strength ? strength + 6 / (1 + i / 5) : 0, reason));
    }));
  }

  // Sample the selection across its length. A manual detour never replaces its identity.
  const { current, round, context, signal } = request;
  const anchor = online[round % online.length];
  const radioSeeds = new Set([anchor]);
  if (request.continuingRadio && current.source.kind === "catalog") {
    radioSeeds.add(current);
  } else if (online.length > 1) {
    radioSeeds.add(online[(round + Math.ceil(online.length / 2)) % online.length]);
  }
  for (const seed of radioSeeds) {
    if (seed.source.kind !== "catalog") continue;
    const { provider, providerId } = seed.source;
    if (provider !== "massive") {
      source(lookup("radio:" + seed.id, () => catalogApi.watchNext(provider, providerId)),
        weights.radio, `Similar to ${seed.title}`);
    }
  }
  const artist = context?.kind === "artist" && context.route?.page === "catalogArtist" ? context.route : anchor.artistRoute;
  if (artist?.page === "catalogArtist" && artist.provider !== "massive") {
    const page = artistPage(artist);
    requests.push(page.then(async (data) => {
      signal.throwIfAborted();
      for (const t of data.topTracks) offer(fromCatalog(t), weights.artist, `More from ${data.artist.name}`);
      const others = data.relatedArtists ?? [];
      const other = others[round % others.length];
      const albums = data.albums.filter((a) => a.provider === "youtubemusic" && a.providerId !==
        (anchor.albumRoute?.page === "catalogAlbum" ? anchor.albumRoute.id : null));
      const album = albums[round % albums.length];
      const extras: Promise<void>[] = [];
      if (other) extras.push(artistPage({ provider: other.provider, id: other.providerId }).then((detail) => {
        if (!signal.aborted) for (const t of detail.topTracks) offer(fromCatalog(t), weights.related, `Related to ${data.artist.name}`);
      }));
      if (album) extras.push(release({ provider: album.provider, id: album.providerId }).then((detail) => {
        if (!signal.aborted) for (const t of albumTracks(detail)) offer(fromCatalog(t), weights.artist, `From ${album.title}`);
      }));
      await Promise.allSettled(extras);
    }));
  } else if (anchor.artistName && artistKey(anchor.artistName)) {
    const name = anchor.artistName;
    source(lookup("artist-search:" + artistKey(name), async () => (await catalogApi.search(name)).data.tracks)
      .then((tracks) => tracks.filter((t) => artistKey(t.artistName) === artistKey(name))), 0, "");
  }
  if (anchor.albumRoute?.page === "catalogAlbum" && anchor.albumRoute.provider === "youtubemusic" && context?.kind === "track") {
    source(release(anchor.albumRoute).then(albumTracks), weights.artist, `From ${anchor.albumTitle ?? "the same album"}`);
  }
  return requests;
}

export async function recommendTracks(request: Request): Promise<Recommendation[]> {
  const { current, original, context, exclude, signal } = request;
  signal.throwIfAborted();
  const artistMode = context?.kind === "artist";
  const roots = original.length ? original : [current];
  const artists = new Set(roots.map((t) => artistKey(t.artistName)).filter(Boolean));
  if (artistMode && artistKey(context.title)) artists.add(artistKey(context.title));
  const styles = new Map<string, number>();
  for (const track of roots) {
    for (const style of genres(track.genre)) styles.set(style, (styles.get(style) ?? 0) + 1);
  }
  const strongest = Math.max(1, ...styles.values());
  const currentArtist = artistKey(current.artistName);
  const tempos = roots.flatMap((t) => t.bpm && t.bpm > 0 ? [t.bpm] : []).sort((a, b) => a - b);
  const tempo = tempos[Math.floor(tempos.length / 2)];
  const candidates = new Map<string, Candidate>();
  const corroborated = new Set<string>();
  const blocked = new Set([...exclude, ...recordingKeys(current), ...useTasteStore.getState().profile.hidden]);

  function offer(track: PlayerTrack | null, strength = 0, reason = "") {
    if (!track?.title.trim() || track.title === "Unknown" || blocked.has(track.id)) return;
    if (track.source.kind === "catalog" && track.source.playback !== "full") return;
    const artist = artistKey(track.artistName);
    const sameArtist = artists.has(artist);
    const style = genres(track.genre).find((g) => styles.has(g));
    if (!strength && !sameArtist && !style) return;
    const keys = recordingKeys(track);
    if (keys.some((key) => blocked.has(key))) return;
    let score = strength;
    if (style) {
      score += weights.genre * (0.6 + 0.4 * styles.get(style)! / strongest);
      if (!reason) reason = `Shared genre · ${style}`;
    } else if (styles.size && track.genre) {
      score -= 18;
    }
    if (sameArtist) {
      score += strength || style ? 5 : weights.artist;
      if (!reason) reason = `More from ${track.artistName}`;
    }
    if (artist && artist === currentArtist && track.albumTitle && track.albumTitle === current.albumTitle) {
      score += weights.album;
    }
    if (tempo && track.bpm && track.bpm > 0 && Math.abs(tempo - track.bpm) / tempo < 0.09) score += weights.tempo;
    const prior = candidates.get(track.id);
    if (!prior || score > prior.score) candidates.set(track.id, { track, reason, score, artist, keys });
    if (prior && prior.reason !== reason) corroborated.add(track.id);
  }

  const online = roots.filter((t) => t.source.kind === "catalog");
  const requests = catalogSources(request, online, offer);
  const settled = Promise.allSettled(requests);
  const library = useLibraryStore.getState();
  const liked = useCatalogLikes.getState().tracks;
  const likes = new Set([...liked.map((t) => t.id), ...library.likedTracks.map((t) => `local:${t.id}`)]);
  if (artistMode) for (const track of roots) offer(track, weights.artist, `More from ${context.title}`);
  if (online.length) {
    for (const track of [...liked, ...useListeningHistoryStore.getState().tracks]) if (track.source.kind === "catalog") offer(track);
  }
  for (let i = 0; i < library.tracks.length; i++) {
    if (i && i % 1000 === 0) {
      await new Promise((resolve) => setTimeout(resolve, 0));
      signal.throwIfAborted();
    }
    const t = library.tracks[i];
    if (artists.has(artistKey(t.artistName)) || genres(t.genre).some((g) => styles.has(g))) {
      offer(fromLocal(t));
    }
  }

  signal.throwIfAborted();
  const results = await Promise.race([settled, new Promise<never>((_, reject) => {
    signal.addEventListener("abort", () => reject(signal.reason), { once: true });
  })]);
  signal.throwIfAborted();
  for (const id of corroborated) candidates.get(id)!.score += weights.corroboration;
  const selected = rankCandidates(candidates, artists, blocked, likes, request);
  if (!selected.length && results.length && results.every((r) => r.status === "rejected")) {
    throw new Error("No recommendation provider responded");
  }
  return selected;
}

function rankCandidates(candidates: Map<string, Candidate>, artists: Set<string>, blocked: Set<string>,
  likes: Set<string>, request: Request,
): Recommendation[] {
  const { limit, context } = request;
  const artistMode = context?.kind === "artist";
  const history = useListeningHistoryStore.getState();
  const feedback = new Map(history.feedback.map((item) => [item.id, item]));
  const affinity = new Map<string, number>();
  function reward(name: string | null, genre: string | null | undefined, amount: number) {
    for (const key of [artistKey(name), ...genres(genre).map((g) => "genre:" + g)]) {
      if (key) affinity.set(key, (affinity.get(key) ?? 0) + amount);
    }
  }
  for (const entry of history.feedback) reward(entry.artistName, entry.genre, Math.min(3, entry.completions));
  for (const { track, outcome } of history.session.slice(0, 8)) {
    if (outcome === "skipped") reward(track.artistName, null, -2);
    else reward(track.artistName, track.genre, outcome === "completed" ? 3 : 1);
  }
  const ratings = useRatingStore.getState().ratings;
  const { preferences, fewer, avoid, more, hidden } = useTasteStore.getState().profile;
  for (const artist of preferences.artists) reward(artist.name, null, 6);
  for (const style of preferences.genres) reward(null, style, 4);
  for (const seed of more) reward(seed.artist.name, seed.genre, 4);
  hidden.forEach((key) => blocked.add(key));
  const ranked: Candidate[] = [];
  for (const item of candidates.values()) {
    const { track, artist } = item;
    if (genres(track.genre).some((g) => avoid.includes(g))) continue;
    if (fewer.includes(artistKey(artistFor(track).name))) item.score -= 32;
    const stats = feedback.get(track.id);
    const plays = history.plays[track.id] ?? 0;
    const recent = history.tracks.findIndex((t) => t.id === track.id);
    const { albumRoute, artistRoute } = track;
    const rating = ratings["track:" + track.id];
    if (rating != null) item.score += (rating - 5) * 2;
    if (albumRoute?.page === "album") item.score += (ratings["album:" + albumRoute.id] ?? 5) - 5;
    if (artistRoute?.page === "artist") item.score += (ratings["artist:" + artistRoute.id] ?? 5) - 5;
    item.score += Math.min(8, affinity.get(artist) ?? 0);
    if (artistMode && artists.has(artist)) item.score += 15;
    item.score += Math.min(6, Math.max(0, ...genres(track.genre).map((g) => affinity.get("genre:" + g) ?? 0)));
    if (likes.has(track.id)) item.score += weights.like;
    if (!stats && !plays && !likes.has(track.id)) item.score += weights.discovery;
    item.score += Math.min(8, (stats?.completions ?? 0) * 2 + plays);
    item.score -= weights.skip * Math.min(3, stats?.skips ?? 0);
    if (recent >= 0) item.score -= weights.recent / (1 + recent / 4);
    if (item.score >= weights.minScore) ranked.push(item);
  }
  // Re-score the next slot against already selected artists instead of sorting once.
  const counts = new Map<string, number>();
  const selected: Recommendation[] = [];
  let previous = artistKey(request.tail.artistName);
  while (selected.length < limit) {
    let best: Candidate | undefined;
    let high = -Infinity;
    for (const item of ranked) {
      const count = counts.get(item.artist) ?? 0;
      if (count >= (artistMode && artists.has(item.artist) ? 5 : weights.artistCap)) continue;
      const score = item.score - count * weights.repeatedArtist - (item.artist === previous ? weights.consecutive : 0);
      if (score > high && !item.keys.some((key) => blocked.has(key))) {
        high = score;
        best = item;
      }
    }
    if (!best) break;
    selected.push({ track: best.track, reason: best.reason });
    for (const key of best.keys) blocked.add(key);
    previous = best.artist;
    counts.set(previous, (counts.get(previous) ?? 0) + 1);
  }
  return selected;
}
