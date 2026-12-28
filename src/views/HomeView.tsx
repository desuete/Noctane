import { useEffect, useMemo, useRef, useState, type MouseEvent, type PointerEvent, type ReactNode } from "react";
import { AudioLines, CloudOff, Moon, Pause, Play, Repeat } from "lucide-react";
import { TrackArtistCredit } from "@/components/catalog/CatalogTrackRow";
import { Artwork } from "@/components/ui/Artwork";
import { Button } from "@/components/ui/Button";
import { EntityLink } from "@/components/library/EntityLink";
import { useCatalogLikes } from "@/components/library/LikeIndicator";
import { TrackQueueMenu } from "@/components/player/TrackQueueMenu";
import { currentTrack, usePlayerStore } from "@/store/playerStore";
import { useListeningHistoryStore } from "@/store/listeningHistoryStore";
import { useCatalogStore } from "@/store/catalogStore";
import { useLibraryStore } from "@/store/libraryStore";
import { navigate } from "@/store/navigationStore";
import { formatTrackArtists, trackArtistCredits } from "@/utils/trackArtists";
import type { Artist } from "@/types/music";
import { PROVIDER_NAMES, type CatalogTrack } from "@/types/catalog";
import { localQueue } from "@/playback/sources";
import { useHomePicks } from "@/hooks/useHomePicks";
import type { Suggestion } from "@/playback/homeRecommendations";
import { HomeFeedback } from "./HomeFeedback";
import type { PlayerTrack } from "@/playback/types";
import { useYtDlpPrefetch } from "@/hooks/useYtDlpPrefetch";
import { HomeArtwork, HomeCarousel, playHomeTrack } from "./HomeCarousel";
import "./HomeView.css";

const CATALOG_SHELF_LIMIT = 24;
const STRIP_COUNT = 6;
const ARTIST_COUNT = 4;
const SKELETON_CARDS = [0, 1, 2, 3, 4, 5];

function uniqueTracks(tracks: PlayerTrack[]) {
  const seen = new Set<string>();
  const result: PlayerTrack[] = [];
  for (const track of tracks) {
    if (seen.has(track.id)) continue;
    seen.add(track.id);
    result.push(track);
    if (result.length === CATALOG_SHELF_LIMIT) break;
  }
  return result;
}

type MixSources = { recommendations: PlayerTrack[]; saved: PlayerTrack[]; recent: PlayerTrack[]; personal: boolean; allowed: (track: PlayerTrack) => boolean };

function MixActions({ sources: { recommendations, saved, recent, personal, allowed }, close }: { sources: MixSources; close: () => void }) {
  const plays = useListeningHistoryStore((state) => state.plays);
  const library = useLibraryStore((state) => state.tracks);
  const repeats = [...recent].sort((a, b) => (plays[b.id] ?? 1) - (plays[a.id] ?? 1));
  const daily = personal ? recommendations : uniqueTracks([...recommendations, ...saved, ...recent]);
  const night = useMemo(() => {
    const mood = /night|moon|dream|chill|acoustic|slow|sleep|lo-?fi|ambient|downtempo|melodic/i;
    if (personal) return recommendations.filter((t) => mood.test(t.genre ?? ""));
    const local = library.filter((track) => track.filePath && track.genre && mood.test(track.genre));
    return uniqueTracks([
      ...localQueue(local.slice(0, CATALOG_SHELF_LIMIT)).filter(allowed),
      ...[...recent, ...saved, ...recommendations].filter((track) => mood.test(track.title) || mood.test(track.albumTitle ?? "")),
    ]);
  }, [library, recent, saved, recommendations, personal, allowed]);
  const mixes = [
    { title: "Daily Mix", description: "Music based on your taste.", icon: AudioLines, tracks: daily },
    { title: "Late Night", description: "A mix for after dark.", icon: Moon, tracks: night.length ? night : daily, shuffle: !night.length },
    { title: "On Repeat", description: "The tracks you can’t stop playing.", icon: Repeat,
      tracks: personal ? repeats.filter((track) => plays[track.id] > 1) : uniqueTracks([...repeats, ...saved]) },
  ];
  return mixes.filter((mix) => !personal || (!mix.shuffle && mix.tracks.length >= 2))
    .map(({ title, description, icon: Icon, tracks, shuffle = false }) => (
    <Button key={title} variant="ghost" title={description} disabled={!tracks.length} onClick={() => {
      close();
      usePlayerStore.getState().playQueue(tracks, 0, { shuffle, context: { kind: "playlist", title } });
    }}>
      <Icon size={18} aria-hidden="true" />Play {title}
    </Button>
  ));
}

function HomeTrack({ track, mixes, catalog, suggestion }: {
  track: PlayerTrack; mixes?: MixSources; catalog?: CatalogTrack; suggestion?: Suggestion;
}) {
  const [menuOpen, setMenuOpen] = useState(false);
  const active = usePlayerStore((s) => currentTrack(s)?.id === track.id);
  const playing = usePlayerStore((s) => active && (s.status === "playing" || s.status === "loading"));
  const label = `${playing ? "Pause" : "Play"} ${track.title}`;
  const prefetch = useYtDlpPrefetch(!active && track.source.kind === "catalog" && track.source.provider === "youtubemusic"
    ? track.source.providerId : null);
  const close = () => setMenuOpen(false);

  return (
    <li className={mixes ? "home-strip" : "home-poster"} aria-current={active || undefined}>
      <button type="button" className="home-picture" title={label} aria-label={mixes ? label : `${label} on the wall`}
        onClick={() => { prefetch.cancel(); playHomeTrack(track); }}
        onPointerEnter={(event) => prefetch.hover(event.pointerType)} onPointerLeave={prefetch.leave}
        onFocus={(event) => prefetch.focus(event.currentTarget)} onBlur={prefetch.blur}>
        <HomeArtwork track={track} className="home-picture-art" />
        <span className="home-picture-title">{track.title}</span>
        <span className="home-play" aria-hidden="true">
          {playing ? <Pause size={16} fill="currentColor" /> : <Play size={16} fill="currentColor" />}
        </span>
      </button>
      <TrackQueueMenu title={track.title} open={menuOpen} onOpen={() => setMenuOpen(true)} onClose={close}
        localId={track.source.kind === "local" ? Number(track.id.slice(6)) : undefined} getTrack={() => track}>
        {catalog ? <TrackArtistCredit track={catalog} /> :
          <EntityLink route={track.artistRoute}>{formatTrackArtists(track)}</EntityLink>}
        {track.albumRoute && track.albumTitle && <EntityLink route={track.albumRoute}>{track.albumTitle}</EntityLink>}
        <HomeFeedback track={track} suggestion={suggestion} close={close} />
        {mixes && <MixActions sources={mixes} close={close} />}
      </TrackQueueMenu>
    </li>
  );
}

function HomeArtists({ artists, tracks }: { artists: Artist[]; tracks: PlayerTrack[] }) {
  const currentId = usePlayerStore((state) => currentTrack(state)?.id);
  const playing = usePlayerStore((state) => state.status === "playing" || state.status === "loading");
  const rows = new Map<string, ReactNode>();
  // The prototype features covers 1, 2, 5 and 6. Fill repeated or missing credits from the remaining music.
  for (const track of [tracks[0], tracks[1], tracks[4], tracks[5], ...tracks]) {
    if (rows.size === ARTIST_COUNT) break;
    if (!track || (!track.artistName && !track.artistCredits?.length)) continue;
    const credit = trackArtistCredits(track)[0];
    const name = credit.text.split(" & ")[0];
    if (rows.has(name)) continue;
    const route = credit.artistRef ? { page: "catalogArtist" as const, ...credit.artistRef } : track.artistRoute;
    rows.set(name, <li key={name} className="home-artist" aria-current={currentId === track.id || undefined}>
      <EntityLink route={route} className="home-artist-name">{name}</EntityLink>
      <button type="button" className="home-artist-play" aria-label={`${playing && currentId === track.id ? "Pause" : "Play"} ${track.title} by ${name}`}
        onClick={() => playHomeTrack(track)}>
        <HomeArtwork track={track} className="home-artist-art" />
      </button>
    </li>);
  }
  for (const artist of artists) {
    if (rows.size === ARTIST_COUNT) break;
    if (!rows.has(artist.name)) rows.set(artist.name,
      <li key={artist.name} className="home-artist">
        <button type="button" className="home-artist-link" onClick={() => navigate({ page: "artist", id: artist.id })}>
          <span className="home-artist-name truncate">{artist.name}</span>
          <Artwork path={artist.imagePath} kind="artist" className="home-artist-art" />
        </button>
      </li>);
  }
  if (!rows.size) return null;
  return (
    <section aria-labelledby="artists-heading">
      <h2 className="home-big" id="artists-heading">Your artists</h2>
      <ul>{Array.from(rows.values())}</ul>
    </section>
  );
}

const CARD = ".home-cover, .home-strip, .home-artist, .home-poster";
function quiet() {
  return document.documentElement.hasAttribute("data-reduce-motion") || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
}

function tilt(event: PointerEvent) {
  if (event.pointerType === "touch" || event.buttons || quiet()) return;
  const card = (event.target as Element).closest<HTMLElement>(CARD);
  if (!card || (event.target as Element).closest("dialog")) return;
  const rect = card.getBoundingClientRect();
  const x = event.clientX - rect.left;
  const y = event.clientY - rect.top;
  card.style.setProperty("--tilt", `perspective(600px) rotateX(${7 - y / rect.height * 14}deg) rotateY(${x / rect.width * 14 - 7}deg)`);
}

function ripple(event: MouseEvent<HTMLDivElement>) {
  if (quiet() || !(event.target as Element).closest(CARD)) return;
  const page = event.currentTarget;
  const ring = page.querySelector<HTMLElement>(".home-ripple")!;
  const rect = page.getBoundingClientRect();
  const card = (event.target as Element).getBoundingClientRect();
  ring.style.left = `${(event.detail ? event.clientX : card.left + card.width / 2) - rect.left}px`;
  ring.style.top = `${(event.detail ? event.clientY : card.top + card.height / 2) - rect.top + page.scrollTop}px`;
  ring.animate?.([{ transform: "scale(1)", opacity: 1 }, { transform: "scale(5)", opacity: 0 }], { duration: 600, easing: "ease-out" });
}

function CatalogLoading() {
  return (
    <section className="home-music-shelf" aria-busy="true" aria-label="Loading music catalog">
      <div className="home-shelf-heading"><h2>Loading music catalog…</h2></div>
      <ul className="home-shelf-items home-skeleton" aria-hidden="true">
        {SKELETON_CARDS.map((number) => <li key={number}><span /><span /></li>)}
      </ul>
    </section>
  );
}

export function HomeView({ recent = [] }: { recent?: PlayerTrack[] }) {
  const page = useRef<HTMLDivElement>(null);
  const home = useCatalogStore((state) => state.home);
  const status = useCatalogStore((state) => state.status);
  const error = useCatalogStore((state) => state.error);
  const stale = useCatalogStore((state) => state.stale);
  const loadHome = useCatalogStore((state) => state.loadHome);
  const library = useLibraryStore((state) => state.tracks);
  const liked = useLibraryStore((state) => state.likedTracks);
  const catalogLikes = useCatalogLikes((state) => state.tracks);
  const artists = useLibraryStore((state) => state.artists);
  const catalog = useMemo(() => home?.sections.flatMap((section) =>
    section.items.slice(0, CATALOG_SHELF_LIMIT).flatMap((item) => item.kind === "track" ? [item.data] : [])) ?? [], [home]);
  const providerDisabled = !!error?.includes("is turned off in Settings");
  const [retry, setRetry] = useState(0);
  const { personal, allowed, ranked, waiting, tracks } = useHomePicks(catalog, providerDisabled, retry);
  const recommendations = uniqueTracks(tracks);
  const suggestions = new Map(ranked.map((item) => [item.track.id, item]));
  const local = useMemo(() => localQueue(library.filter((track) => track.filePath)
    .sort((a, b) => b.addedAt - a.addedAt || b.id - a.id).slice(0, CATALOG_SHELF_LIMIT)), [library]);
  const saved = useMemo(() => uniqueTracks([
    ...catalogLikes.slice(0, CATALOG_SHELF_LIMIT),
    ...localQueue(liked.slice(0, CATALOG_SHELF_LIMIT)),
    ...local,
  ]), [catalogLikes, liked, local]);

  // Playing or liking a track shouldn't move the cards under the pointer.
  const [onArrival] = useState(() => {
    const current = currentTrack(usePlayerStore.getState());
    return uniqueTracks([...(current ? [current] : []), ...recent, ...saved]);
  });
  const listening = uniqueTracks([...onArrival, ...local].filter(allowed));
  const covers = (personal ? recommendations : uniqueTracks([...listening, ...recommendations.slice(STRIP_COUNT), ...recommendations])).slice(0, STRIP_COUNT);
  const pool = uniqueTracks([...recommendations, ...listening]);
  const strips = personal ? recommendations.slice(STRIP_COUNT, STRIP_COUNT * 2)
    : uniqueTracks([...pool.filter((track) => !covers.some((cover) => cover.id === track.id)), ...pool]).slice(0, STRIP_COUNT);
  const wall = personal ? recommendations.slice(STRIP_COUNT * 2) : uniqueTracks([...covers, ...strips]);
  const mixes = { recommendations, personal, allowed, saved: saved.filter(allowed), recent: recent.filter(allowed) };

  useEffect(() => {
    if (useCatalogStore.getState().status === "idle") void loadHome();
  }, [status, loadHome]);

  useEffect(() => {
    if (typeof IntersectionObserver === "undefined" || quiet()) return;
    const observer = new IntersectionObserver((entries) => {
      entries.filter((entry) => entry.isIntersecting).forEach(({ target }, n) => {
        observer.unobserve(target);
        target.setAttribute("data-revealed", "");
        if (quiet()) return;
        const strip = target.matches(".home-strip");
        target.animate([{ opacity: 0, translate: strip ? "0 60px" : "0 50px", scale: strip ? .8 : 1 }, { opacity: 1, translate: "0 0", scale: 1 }],
          { duration: strip ? 550 : 600, delay: n * (strip ? 50 : 70), easing: "cubic-bezier(.2,.9,.3,1.2)", fill: "backwards" });
      });
    }, { root: page.current });
    page.current?.querySelectorAll(":is(.home-strip, .home-big, .home-artist, .home-poster):not([data-revealed])")
      .forEach((item) => observer.observe(item));
    return () => observer.disconnect();
  }, [home, artists, saved, recent, ranked]);

  const hasOnline = recommendations.some((t) => t.source.kind === "catalog");
  const unavailable = home?.providers.filter((provider) => !provider.ok) ?? [];
  const loading = waiting || (!home && (status === "idle" || status === "loading"));
  const failed = status === "error" || !!error;
  const providerNames = unavailable.map(({ provider }) => PROVIDER_NAMES[provider]).join(", ");
  const message = providerDisabled ? "YouTube Music is turned off in Settings." : (failed || stale) && hasOnline
    ? "Showing saved catalog results. The latest music catalog could not be loaded."
    : failed || stale
      ? "The music catalog could not be reached. Check your connection and try again."
      : unavailable.length
        ? `${providerNames} ${unavailable.length === 1 ? "is" : "are"} unavailable right now.`
        : !recommendations.length && !loading
          ? personal ? "No matches yet. Try another artist or genre in Settings → Personalization." : "The music catalog has no recommendations right now."
          : null;

  return (
    <div className="home-page home-stage" ref={page} tabIndex={0} onPointerMove={tilt} onClick={ripple}
      onPointerOut={(event) => {
        const card = (event.target as Element).closest<HTMLElement>(CARD);
        if (card && (!(event.relatedTarget instanceof Node) || !card.contains(event.relatedTarget))) {
          card.style.removeProperty("--tilt");
        }
      }}>
      {message && (
        <div className="home-catalog-notice">
          <CloudOff size={19} aria-hidden="true" />
          <p role="status">{message}</p>
          <Button variant="ghost" className="home-text-action" onClick={() => { setRetry((n) => n + 1); void loadHome(true); }}>Retry</Button>
          {!hasOnline && <Button variant="ghost" className="home-text-action" onClick={() => navigate({ page: "library" })}>Open library</Button>}
        </div>
      )}
      {covers.length > 0 && <HomeCarousel tracks={covers} allowed={allowed} suggestions={suggestions} mixes={personal && !strips.length
        ? (close) => <MixActions sources={mixes} close={close} /> : undefined} />}
      {strips.length > 0 && (
        <section aria-label="Made for You">
          <ul className="home-strips">
            {strips.map((track) => <HomeTrack key={track.id} track={track} mixes={mixes} suggestion={suggestions.get(track.id)}
              catalog={catalog.find((song) => song.key === track.id)} />)}
          </ul>
        </section>
      )}
      <HomeArtists artists={personal ? [] : artists} tracks={personal ? recommendations : uniqueTracks([...wall, ...listening, ...recommendations])} />
      {wall.length > 0 && (
        <section className="home-wall" aria-labelledby="wall-heading">
          <h2 className="home-big" id="wall-heading">The wall</h2>
          <ul>{wall.map((track) => <HomeTrack key={track.id} track={track} suggestion={suggestions.get(track.id)} />)}</ul>
        </section>
      )}
      {loading && !covers.length && <CatalogLoading />}
      <span className="home-ripple" aria-hidden="true" />
    </div>
  );
}
