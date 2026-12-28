import { useEffect, useMemo, useRef, useState, type CSSProperties, type RefObject } from "react";
import { ChevronRight, History, Search, X } from "lucide-react";
import { CatalogAlbumCard, CatalogArtistCard } from "@/components/catalog/CatalogCards";
import { CatalogNotice } from "@/components/catalog/CatalogNotice";
import { CatalogTrackList } from "@/components/catalog/CatalogTrackList";
import { CatalogTrackRow } from "@/components/catalog/CatalogTrackRow";
import { AlbumCard, ArtistCard, PlaylistCard } from "@/components/library/Cards";
import { TrackList } from "@/components/library/TrackList";
import { Button } from "@/components/ui/Button";
import { EmptyState } from "@/components/ui/EmptyState";
import { ErrorNotice } from "@/components/ui/ErrorNotice";
import { PageScroll } from "@/components/ui/Layout";
import { MusicLoading, MusicSection } from "@/components/ui/MusicPage";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { useLibraryQuery } from "@/hooks/useLibraryQuery";
import { libraryApi } from "@/services/libraryApi";
import { useSettingsStore } from "@/store/settingsStore";
import { useSearchHistory } from "@/store/searchHistory";
import { useLibraryStore } from "@/store/libraryStore";
import { useNavigationStore } from "@/store/navigationStore";
import { useScopeStore } from "@/store/scopeStore";
import type { CatalogArtist, CatalogTrack, SearchResults } from "@/types/catalog";
import type { Artist, Track } from "@/types/music";
import { formatTrackArtists, trackArtistCredits } from "@/utils/trackArtists";
import { pluralize } from "@/utils/format";
import { useOnlineSearch } from "./online/useOnlineSearch";
import { SearchArtwork, fold, matchesSearch, ripple, tilt } from "./SearchArtwork";
import "./SearchView.css";

const TRACKS_SHOWN = 12;
const ALBUMS_SHOWN = 12;
const ARTISTS_SHOWN = 3;
const FEATURED_TRACKS = 3;
const SEARCH_COLUMNS = { album: true };
const LOCAL_COLUMNS = { artwork: true, album: true };

function SeeAll({ page }: { page: "songs" | "artists" | "albums" }) {
  return (
    <Button variant="ghost" aria-label={`See all ${page}`} onClick={() => {
      useScopeStore.getState().setScope("online");
      useNavigationStore.getState().navigate({ page }, { keepQuery: true });
    }}>
      See all <ChevronRight size={15} aria-hidden="true" />
    </Button>
  );
}

const filters = ["All", "Songs", "Artists", "Albums", "Playlists"] as const;
type Filter = typeof filters[number];

async function localSongs(query: string, limit: number) {
  const tracks = await libraryApi.searchTracks(query, limit);
  if (tracks.length >= limit) return tracks;
  // SQLite LIKE misses accent variants. Keep the ranked results and fill remaining slots.
  const terms = fold(query);
  const ids = new Set(tracks.map((track) => track.id));
  const results = [...tracks];
  for (const track of useLibraryStore.getState().tracks) {
    if (!ids.has(track.id) && matchesSearch(terms, track.title, track.artistName, track.albumTitle)) {
      results.push(track);
      if (results.length === limit) break;
    }
  }
  return results;
}

function useLocalMatches(typed: string, filter: Filter) {
  const query = useDebouncedValue(typed, 200);
  const songs = filter === "All" || filter === "Songs";
  const { data, error, loading } = useLibraryQuery(async () => ({
    query, filter, tracks: query && songs ? await localSongs(query, filter === "Songs" ? 100 : 8) : [],
  }), [query, filter]);
  const tracks = songs && data?.query === typed && data.filter === filter ? data.tracks : [];
  const playlists = useLibraryStore((s) => s.playlists);
  const artists = useLibraryStore((s) => s.artists);
  const albums = useLibraryStore((s) => s.albums);
  const terms = fold(typed);
  const collections = useMemo(() => ({
    matches: terms && (filter === "Playlists" || filter === "All") ? playlists.filter((item) => matchesSearch(terms, item.name)) : [],
    people: terms && (filter === "Artists" || filter === "All") ? artists.filter((item) => matchesSearch(terms, item.name)) : [],
    records: terms && (filter === "Albums" || filter === "All") ? albums.filter((item) => matchesSearch(terms, item.title, item.artistName)) : [],
  }), [terms, filter, playlists, artists, albums]);
  return { ...collections, tracks, loading, error: songs && typed === query ? error : null };
}

type LocalResults = ReturnType<typeof useLocalMatches>;
type Feature = { source: "catalog"; artist: CatalogArtist; tracks: CatalogTrack[] }
  | { source: "local"; artist: Artist; tracks: Track[] };

function featuredArtist(terms: string, data: SearchResults | null, local: LocalResults): Feature | null {
  if (terms.length < 2) return null;
  const person = local.people.find((artist) => fold(artist.name) === terms)
    ?? local.people.find((artist) => fold(artist.name).startsWith(terms));
  const songs = person ? local.tracks.filter((track) => track.artistId === person.id) : [];
  if (person && songs.length && fold(person.name) === terms) return { source: "local", artist: person, tracks: songs };

  if (data?.artists.length) {
    // The first artist returned can be a namesake. Prefer the actual credited artist.
    const credits = data.tracks.map((track) => trackArtistCredits(track)
      .map((credit, i) => ({ name: fold(credit.text), ref: credit.artistRef ?? (i === 0 ? track.artistRef : null) }))
      .filter(({ name }) => name.startsWith(terms)));
    for (const artist of data.artists) {
      const tracks = data.tracks.filter((_, i) => credits[i].some(({ name, ref }) =>
        ref ? ref.provider === artist.provider && ref.id === artist.providerId : name === fold(artist.name)));
      if (tracks.length) return { source: "catalog", artist, tracks };
    }
    // A namesake with no credited songs shouldn't displace matching covers.
    if (!data.tracks.length && !local.tracks.length) {
      const exact = data.artists.find((artist) => artist.imageUrl && fold(artist.name) === terms);
      if (exact) return { source: "catalog", artist: exact, tracks: [] };
    }
  }
  return person && songs.length ? { source: "local", artist: person, tracks: songs } : null;
}

function ArtistResult({ feature }: { feature: Feature }) {
  const name = feature.artist.name;
  const guests = feature.source === "catalog" ? new Set(feature.tracks.slice(0, FEATURED_TRACKS)
    .flatMap(trackArtistCredits)
    .filter(({ artistRef }) => artistRef && artistRef.id !== feature.artist.providerId)
    .map(({ text }) => text)) : null;
  return (
    <section className="search-artist" aria-label={name} data-solo={!feature.tracks.length || undefined}>
      <div className="search-ghost" aria-hidden="true" style={{ "--letters": name.length } as CSSProperties}>{name}</div>
      <div className="search-face">
        {feature.source === "local" ? <ArtistCard artist={feature.artist} /> : <>
          <CatalogArtistCard artist={{ ...feature.artist, imageUrl: feature.artist.imageUrl ?? feature.tracks[0]?.artworkUrl }} />
          {feature.tracks.length > 0 && <p>{pluralize(feature.tracks.length, "song")} in results</p>}
          {guests && guests.size > 0 && <p>With {new Intl.ListFormat("en").format([...guests])}</p>}
        </>}
      </div>
      {feature.tracks.length > 0 && <div className="search-songs">
        {feature.source === "local" ? (
          <TrackList tracks={feature.tracks.slice(0, FEATURED_TRACKS)} columns={LOCAL_COLUMNS} presentation="music" playSingle showHeader={false} />
        ) : (
          <div className="music-track-list" role="table" aria-label={`Songs by ${name}`}>
            {feature.tracks.slice(0, FEATURED_TRACKS).map((track) =>
              <CatalogTrackRow key={track.key} track={track} presentation="music" columns={SEARCH_COLUMNS} />)}
          </div>
        )}
      </div>}
    </section>
  );
}

function LocalMatches({ filter, results, feature }: { filter: Filter; results: LocalResults; feature: Feature | null }) {
  const { error, loading, matches, records } = results;
  const featured = feature?.source === "local" ? feature.tracks.slice(0, FEATURED_TRACKS) : [];
  const tracks = results.tracks.filter((track) => !featured.includes(track));
  const people = results.people.filter((artist) => artist !== feature?.artist);
  return (
    <>
      {error && <ErrorNotice title="Could not search your library" message={error} />}
      {tracks.length > 0 && (
        <MusicSection title="Songs in your library" count={tracks.length}>
          <TrackList tracks={tracks} columns={LOCAL_COLUMNS} playSingle rowHeight={56} presentation="music" />
        </MusicSection>
      )}
      {people.length > 0 && <MusicSection title="Artists in your library" count={people.length}>
        <div className="music-release-grid">{people.map((artist) => <ArtistCard key={artist.id} artist={artist} />)}</div>
      </MusicSection>}
      {records.length > 0 && <MusicSection title="Albums in your library" count={records.length}>
        <div className="music-release-grid">{records.map((album) => <AlbumCard key={album.id} album={album} />)}</div>
      </MusicSection>}
      {matches.length > 0 && (
        <MusicSection title="Playlists in your library" count={matches.length}>
          <div className="music-release-grid">{matches.map((playlist) => <PlaylistCard key={playlist.id} playlist={playlist} />)}</div>
        </MusicSection>
      )}
      {filter === "Playlists" && !matches.length && !loading && <EmptyState icon={Search} title="No matching playlists" description="Try a different playlist name." />}
    </>
  );
}

function SearchInput({ inputRef }: { inputRef: RefObject<HTMLInputElement> }) {
  const query = useNavigationStore((s) => s.query);
  const setQuery = useNavigationStore.getState().setQuery;
  return (
    <header className="search-header">
      <h1 id="music-search-title" className="sr-only">Search</h1>
      <div className="search-pill">
        <input
          ref={inputRef}
          autoFocus
          onKeyDown={(event) => {
            if (event.key === "Enter") useSearchHistory.getState().record(query);
            if (event.key === "Escape") setQuery("");
          }}
          type="search"
          name="music-search"
          aria-label="Search music"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          placeholder="type a vibe…"
          autoComplete="off"
          spellCheck={false}
        />
        {query && <button className="app-icon-button" type="button" aria-label="Clear search" onClick={() => {
          setQuery("");
          inputRef.current?.focus();
        }}><X size={25} strokeWidth={4} aria-hidden="true" /></button>}
      </div>
    </header>
  );
}

function RecentSearches({ inputRef, query }: { inputRef: RefObject<HTMLInputElement>; query: string }) {
  const terms = useSearchHistory((s) => s.terms);
  const { clear, remove } = useSearchHistory.getState();
  const privateSession = useSettingsStore((s) => s.privateSession);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  useEffect(() => {
    if (!query || privateSession) return;
    timer.current = setTimeout(() => useSearchHistory.getState().record(query), 1200);
    return () => clearTimeout(timer.current);
  }, [query, privateSession]);
  if (!terms.length) {
    return <p role={query ? undefined : "status"} className="search-recents text-fg-dim">
      <span className="sr-only">Search your library and connected music sources. </span>Your recent searches will show here
    </p>;
  }
  return (
    <section className="search-recents">
      <h2 className="sr-only">Recent searches</h2>
      <ul className="recent-searches">
        {terms.map((term) => (
          <li key={term}>
            <button type="button" title={term} onClick={() => {
              useNavigationStore.getState().setQuery(term);
              inputRef.current?.focus();
            }}>
              <History size={17} aria-hidden="true" /><span className="truncate">{term}</span>
            </button>
            <button type="button" className="app-icon-button" aria-label={`Remove ${term}`} onClick={(event) => {
              const row = event.currentTarget.closest("li");
              const adjacent = row?.nextElementSibling ?? row?.previousElementSibling;
              const next = adjacent?.querySelector<HTMLButtonElement>(".app-icon-button");
              (next ?? inputRef.current)?.focus({ preventScroll: true });
              if (query.toLowerCase() === term.toLowerCase()) clearTimeout(timer.current);
              remove(term);
            }}><X size={16} aria-hidden="true" /></button>
          </li>
        ))}
      </ul>
      <button type="button" className="search-clear" aria-label="Clear all" onClick={() => {
        clearTimeout(timer.current);
        clear();
        inputRef.current?.focus();
      }}>Clear</button>
    </section>
  );
}

function OnlineMatches({ data, filter, feature }: { data: SearchResults; filter: Filter; feature: Feature | null }) {
  const featured = feature?.source === "catalog" ? feature.tracks.slice(0, FEATURED_TRACKS) : [];
  const tracks = filter === "All" || filter === "Songs" ? data.tracks.filter((track) => !featured.includes(track)) : [];
  const artists = filter === "All" || filter === "Artists" ? data.artists.filter((artist) => artist !== feature?.artist) : [];
  const albums = filter === "All" || filter === "Albums" ? data.albums : [];
  if (!tracks.length && !artists.length && !albums.length) {
    if (feature?.source === "catalog") return null;
    return <p role="status" className="text-sm text-fg-dim wrap-anywhere">No online matches for “{data.query}”. Try a different name.</p>;
  }
  return (
    <>
      {(artists.length > 0 || tracks.length > 0) && (
        <div className="music-search-results" data-split={tracks.length > 0 && artists.length > 0 || undefined}>
          {artists.length > 0 && (
            <MusicSection title="Artists" count={artists.length} className="music-artist-rail"
              action={data.artists.length > ARTISTS_SHOWN && <SeeAll page="artists" />}>
              <div className={filter === "Artists" ? "music-release-grid" : "music-artist-matches"}>
                {artists.slice(0, ARTISTS_SHOWN).map((artist, index) => (
                  <div key={artist.key} className={index === 0 && filter === "All" ? "music-search-top" : undefined}>
                    <CatalogArtistCard artist={artist} />
                  </div>
                ))}
              </div>
            </MusicSection>
          )}
          {tracks.length > 0 && (
            <MusicSection title="Songs" count={tracks.length}
              action={data.tracks.length > TRACKS_SHOWN && <SeeAll page="songs" />}>
              <CatalogTrackList tracks={tracks.slice(0, TRACKS_SHOWN)} columns={SEARCH_COLUMNS} presentation="music" hideTitleOnlyHeader />
            </MusicSection>
          )}
        </div>
      )}
      {albums.length > 0 && (
        <MusicSection title="Albums" count={albums.length}
          action={albums.length > ALBUMS_SHOWN && <SeeAll page="albums" />}>
          <div className="music-release-grid">
            {albums.slice(0, ALBUMS_SHOWN).map((album) => <CatalogAlbumCard key={album.key} album={{
              ...album,
              artistName: formatTrackArtists(album),
              artistCredits: album.artistCredits?.some(({ text }) => /[•·]/.test(text)) ? trackArtistCredits(album) : album.artistCredits,
            }} />)}
          </div>
        </MusicSection>
      )}
    </>
  );
}

export function SearchView() {
  const inputRef = useRef<HTMLInputElement>(null);
  const query = useNavigationStore((s) => s.query).trim();
  const [filter, setFilter] = useState<Filter>("All");
  const search = useOnlineSearch(filter !== "Playlists");
  const local = useLocalMatches(query, filter);
  const data = search.data?.query === query ? search.data : null;
  const error = search.query === query ? search.error : null;
  const terms = fold(query);
  const feature = filter === "All" ? featuredArtist(terms, data, local) : null;
  useEffect(() => {
    inputRef.current?.closest(".search-stage")?.querySelector(".music-search-body")?.scrollTo?.(0, 0);
  }, [query, filter]);

  return (
    <div className="music-search search-stage" aria-labelledby="music-search-title" onPointerMove={tilt} onClick={ripple}>
      <SearchInput inputRef={inputRef} />
      <div role="group" aria-label="Search filters" className="music-tabs search-tabs">
        {filters.map((name) => <button key={name} type="button" aria-pressed={name === filter} onClick={() => setFilter(name)}>{name}</button>)}
      </div>
      <PageScroll className="music-page music-search-body">
        <RecentSearches inputRef={inputRef} query={query} />
        <div className="search-matches" onClickCapture={() => useSearchHistory.getState().record(query)}>
          {(!query || filter === "All" || filter === "Songs") && !feature && (
            <SearchArtwork terms={terms} online={data?.tracks} local={local.tracks} />
          )}
          {feature && <ArtistResult key={feature.source === "local" ? feature.artist.id : feature.artist.key} feature={feature} />}
          {query && <>
            {filter !== "Playlists" && (data ? (
              <>
                <CatalogNotice stale={search.stale} providers={data.providers} onRetry={search.reload} />
                <OnlineMatches data={data} filter={filter} feature={feature} />
              </>
            ) : error ? <ErrorNotice title="Search failed" message={error} onRetry={search.reload} />
              : <MusicLoading label="Searching…" />)}
            <LocalMatches filter={filter} results={local} feature={feature} />
          </>}
        </div>
      </PageScroll>
      <span className="search-ripple" aria-hidden="true" />
    </div>
  );
}
