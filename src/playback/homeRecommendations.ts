import { catalogApi } from "@/services/catalogApi";
import type { CatalogTrack } from "@/types/catalog";
import { artistPage, lookup, recordingKeys, type Recommendation } from "./recommendations";
import { catalogQueue } from "./sources";
import { artistFor, artistKey, genreNames, genres, normalize, seedFor, type Seed, type Taste, type TasteArtist } from "./taste";
import type { PlayerTrack } from "./types";

type Affinity = { name: string; score: number };
const albumKey = (artist: string, album: string) => artist + ":" + normalize(album);

export function tasteSignals(profile: Taste, likes: PlayerTrack[]) {
  const { preferences, activity, hidden, more, fewer, avoid } = profile;
  const artists = new Map<string, TasteArtist & Affinity>();
  const styles = new Map<string, Affinity>();
  const albums = new Set<string>();
  const skips = new Map<string, number>();
  const records = new Map(activity.map((entry, order) => [entry.id, { ...entry, order }]));
  const seeds = new Map<string, { seed: Seed; weight: number }>();
  const blocked = new Set(hidden);
  const liked = new Set<string>();
  function artist(a: TasteArtist, amount: number) {
    const key = artistKey(a.name);
    if (!key) return;
    const old = artists.get(key);
    artists.set(key, { ...a, ref: a.ref ?? old?.ref, score: (old?.score ?? 0) + amount });
  }
  function style(name: string, amount: number) {
    const key = normalize(name);
    if (key && !avoid.includes(key)) styles.set(key, { name, score: (styles.get(key)?.score ?? 0) + amount });
  }
  function add(seed: Seed, weight: number) {
    const key = artistKey(seed.artist.name);
    if (blocked.has(seed.id) || fewer.includes(key) || genres(seed.genre).some((g) => avoid.includes(g))) return;
    artist(seed.artist, weight);
    for (const name of genreNames(seed.genre)) style(name, weight * .65);
    if (key && seed.album) albums.add(albumKey(key, seed.album));
    if (seed.radio && seed.radio.provider !== "massive" && weight > (seeds.get(seed.id)?.weight ?? 0)) {
      seeds.set(seed.id, { seed, weight });
    }
  }

  preferences.artists.forEach((a) => artist(a, 16));
  preferences.genres.forEach((g) => style(g, preferences.focus.includes(g) ? 18 : 12));
  more.forEach((seed) => add(seed, 20));
  for (const track of likes) {
    if (recordingKeys(track).some((key) => blocked.has(key))) continue;
    liked.add(track.id);
    add(seedFor(track), 7);
  }
  activity.forEach((entry, order) => {
    const key = artistKey(entry.artist.name);
    if (key && entry.skips) skips.set(key, (skips.get(key) ?? 0) + entry.skips);
    const interest = Math.min(7, entry.plays * 2) + Math.min(8, entry.completions * 4)
      + Math.min(4, entry.queued * 2) + Number(!!entry.collection && entry.plays > 0) - entry.skips * 3;
    if (interest > 0) add(entry, interest * (.4 + .6 / (1 + order / 12)));
  });
  const byScore = (a: Affinity, b: Affinity) => b.score - a.score;
  const favoriteArtists = [...artists.values()].sort(byScore);
  const favoriteGenres = [...styles.values()].sort(byScore);
  const radio = [...seeds.values()].sort((a, b) => b.weight - a.weight).map(({ seed }) => seed);
  return { profile, artists, styles, albums, skips, records, blocked, liked, favoriteArtists, favoriteGenres, radio,
    personal: !!(artists.size || styles.size || radio.length) };
}

type Signals = ReturnType<typeof tasteSignals>;
export type Suggestion = Recommendation & { strength: number; queryGenre?: string };
export const searchMusic = (query: string) => lookup("taste-search:" + query.trim().toLowerCase(), async () => {
  const { data } = await catalogApi.search(query);
  return { artists: data.artists ?? [], tracks: data.tracks ?? [] };
});

// Broad searches also return podcast episodes, beat ads and long compilation videos.
export function genreTracks(tracks: CatalogTrack[]) {
  return tracks.slice(0, 10).filter((t, rank) => {
    if (t.playback.kind !== "full" || !t.title.trim() || /^\s*(episode|podcast)\s*[•·]/i.test(t.artistName ?? "")) return false;
    if (t.genre) return true;
    // Below the leading results, untagged searches often revert to general hits.
    if (rank >= 3) return false;
    if (!t.artistRef && !t.artistCredits?.some((a) => a.artistRef)) return false;
    if (/\b(playlist|compilation|type beat|full album|(?:continuous|music) mix|mix #?\d+|\d+ (?:hours?|minutes?)|tracks|songs for|coffee shop|background music)\b/i.test(t.title)) return false;
    return t.durationMs < 30 * 60_000 && (t.title.length < 65 || /official (?:audio|video)/i.test(t.title));
  }).slice(0, 6);
}

// Use one stable lead and rotate the second seed daily. Catalog calls share autoplay's cache and in-flight requests.
function sample<T>(items: T[], day: number): T[] {
  return items.length < 3 ? items : [items[0], items[1 + day % (items.length - 1)]];
}

export async function discoverMusic(signals: Signals, signal: AbortSignal): Promise<Suggestion[]> {
  const day = Math.floor(Date.now() / 86400000);
  const { favoriteArtists, favoriteGenres, radio, profile: { preferences, fewer } } = signals;
  const requests: Promise<Suggestion[]>[] = [];
  const offer = (tracks: CatalogTrack[], strength: number, reason: string, queryGenre?: string): Suggestion[] =>
    catalogQueue(tracks).filter((t) => artistKey(artistFor(t).name))
      .map((track, i) => ({ track, strength: strength + 4 / (1 + i), reason, queryGenre }));
  const similar = (seed: Seed, strength: number, genre?: string) => {
    const { provider, id } = seed.radio!;
    return lookup("radio:" + seed.id, () => catalogApi.watchNext(provider, id))
      .then((tracks) => offer(genre ? tracks.slice(0, 16) : tracks, strength, `Similar to ${seed.title}`, genre));
  };
  for (const seed of sample(radio.slice(0, 10), day)) {
    requests.push(similar(seed, 26));
  }
  const sources = favoriteArtists.filter((a) => !fewer.includes(artistKey(a.name)) && a.ref && a.ref.provider !== "massive");
  for (const { name } of sample(favoriteGenres, day)) {
    const query = [preferences.sound < 0 ? "melodic" : preferences.sound > 0 ? "aggressive" : "",
      preferences.reach < 0 ? "mainstream" : preferences.reach > 0 ? "underground" : "", name, "music"].filter(Boolean).join(" ");
    // Text search is weaker than an actual genre tag. Never copy a query into track metadata.
    requests.push(searchMusic(query).then(async ({ tracks }) => {
      const songs = offer(genreTracks(tracks), 14, `Found while exploring ${name}`, name);
      if (signal.aborted || radio.length || sources.length || !songs.length) return songs;
      // Start genre-only listeners from an eligible match, respecting hides, skips and conflicting tags.
      const anchor = rankHome(signals, [], songs, 1)[0]?.track;
      if (anchor?.source.kind === "catalog" && anchor.source.provider !== "massive") {
        const related = await similar(seedFor(anchor), 11, name).catch(() => []);
        songs.push(...related);
      }
      return songs;
    }));
  }
  for (const artist of sample(sources, day)) {
    const ref = artist.ref!;
    requests.push(artistPage(ref).then(async (page) => {
      const songs = offer(page.topTracks, 18, `More from ${artist.name}`);
      if (signal.aborted) return songs;
      const related = (page.relatedArtists ?? []).filter((a) => !fewer.includes(artistKey(a.name)) && !signals.artists.has(artistKey(a.name)));
      const next = related.length ? related[day % related.length] : undefined;
      const extras: Promise<Suggestion[]>[] = [];
      if (next) extras.push(artistPage({ provider: next.provider, id: next.providerId })
        .then((detail) => offer(detail.topTracks, 28, `Related to ${artist.name}`)));
      // Without a listening seed, the favorite's own radio broadens an otherwise two-artist mix.
      if (songs.length && !radio.length) {
        const seed = songs[day % songs.length].track;
        extras.push(similar(seedFor(seed), 24));
      }
      for (const result of await Promise.allSettled(extras)) {
        if (result.status === "fulfilled") songs.push(...result.value);
      }
      return songs;
    }));
  }
  const results = await Promise.allSettled(requests);
  signal.throwIfAborted();
  return results.flatMap((result) => result.status === "fulfilled" ? result.value : []);
}

export function rankHome(signals: Signals, pool: PlayerTrack[], discovered: Suggestion[], limit = 24): Suggestion[] {
  const { artists, styles, albums, skips, records, liked, profile } = signals;
  const { preferences, avoid, fewer, seen } = profile;
  const blocked = new Set(signals.blocked);
  const evidence = new Map<string, Suggestion>();
  const candidates = new Map(pool.map((track) => [track.id, track]));
  for (const result of discovered) {
    const prior = evidence.get(result.track.id);
    if (prior?.reason === result.reason) continue;
    const best = prior && prior.strength >= result.strength ? prior : result;
    evidence.set(result.track.id, { ...best, strength: best.strength + (prior ? 5 : 0) });
    candidates.set(result.track.id, result.track);
  }

  const ranked: (Suggestion & { artist: string })[] = [];
  const discovery = artists.size ? preferences.discovery : 0;
  const year = new Date().getFullYear();
  for (const track of candidates.values()) {
    const title = normalize(track.title);
    if (!title || title === "unknown" || blocked.has(track.id) ||
      (track.source.kind === "catalog" ? track.source.playback !== "full" : !track.source.filePath)) continue;
    const credit = artistFor(track);
    const artist = artistKey(credit.name);
    if (!artist) continue;
    const favorite = artists.get(artist);
    const known = credit.ref && favorite?.ref?.provider === credit.ref.provider && favorite.ref.id !== credit.ref.id
      ? undefined : favorite;
    const styleKeys = genres(track.genre);
    if (styleKeys.some((key) => avoid.includes(key))) continue;
    const match = styleKeys.map((g) => styles.get(g)).sort((a, b) => (b?.score ?? 0) - (a?.score ?? 0))[0];
    const hint = evidence.get(track.id);
    const stats = records.get(track.id);
    if (stats && (stats.plays >= 6 || stats.skips >= 2)) continue;
    if (styleKeys.length && !match && !known && (hint?.queryGenre || preferences.genres.length)) continue;
    const reason = known ? `More from ${credit.name}` : match ? `Matches your taste in ${match.name}` : hint?.reason;
    if (!reason) continue;

    // Require a musical connection before applying novelty, era or repetition adjustments.
    let score = hint?.strength ?? 0;
    if (known) score += (hint ? 6 : 20) + Math.min(16, known.score);
    if (match) score += (known || hint ? 4 : 18) + Math.min(16, match.score);
    if (albums.size && track.albumTitle && albums.has(albumKey(artist, track.albumTitle))) score += 5;
    if (hint?.queryGenre && preferences.focus.some((g) => normalize(g) === normalize(hint.queryGenre))) score += 6;
    if (preferences.era && track.year && Number(track.year) > 1000) {
      score += preferences.era * Math.max(-7, Math.min(7, Number(track.year) - year + 6));
    }
    score += known ? -discovery * 11 : 4 + discovery * 12;
    if (liked.has(track.id)) score -= 5;
    if (stats) score -= stats.plays * 4 + (stats.order < 6 ? 9 : 0) + stats.skips * 8;
    const misses = skips.get(artist) ?? 0;
    if (misses >= 2) score -= Math.min(30, misses * 6);
    if (fewer.includes(artist)) score -= 40;
    if (score < 10) continue;
    const last = seen.indexOf(track.id);
    if (last >= 0) score -= 30 / (1 + last / 16);
    ranked.push({ track, reason, strength: score, artist, queryGenre: hint?.queryGenre });
  }
  ranked.sort((a, b) => b.strength - a.strength);
  const selected: Suggestion[] = [];
  const counts = new Map<string, number>();
  // Give each artist a turn before using a second track.
  for (const count of [0, 1]) {
    for (const item of ranked) {
      if ((counts.get(item.artist) ?? 0) !== count) continue;
      if (count && (fewer.includes(item.artist) || (skips.get(item.artist) ?? 0) >= 2)) continue;
      const keys = recordingKeys(item.track);
      if (keys.some((key) => blocked.has(key))) continue;
      selected.push(item);
      keys.forEach((key) => blocked.add(key));
      counts.set(item.artist, count + 1);
      if (selected.length >= limit) return selected;
    }
  }
  return selected;
}
