import { useEffect, useRef, useState, type RefObject } from "react";
import { ChevronRight, History, Search, X } from "lucide-react";
import { CatalogAlbumCard, CatalogArtistCard } from "@/components/catalog/CatalogCards";
import { CatalogNotice } from "@/components/catalog/CatalogNotice";
import { CatalogTrackList } from "@/components/catalog/CatalogTrackList";
import { AlbumCard, ArtistCard, PlaylistCard } from "@/components/library/Cards";
import { TrackList } from "@/components/library/TrackList";
import { Button } from "@/components/ui/Button";
import { EmptyState } from "@/components/ui/EmptyState";
import { ErrorNotice } from "@/components/ui/ErrorNotice";
import { PageScroll } from "@/components/ui/Layout";
import { MusicLoading, MusicSection } from "@/components/ui/MusicPage";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { useLibraryQuery } from "@/hooks/useLibraryQuery";
import { matchesText } from "@/library/search";
import { libraryApi } from "@/services/libraryApi";
import { useSettingsStore } from "@/store/settingsStore";
import { useSearchHistory } from "@/store/searchHistory";
import { useLibraryStore } from "@/store/libraryStore";
import { useNavigationStore } from "@/store/navigationStore";
import { useScopeStore } from "@/store/scopeStore";
import type { SearchResults } from "@/types/catalog";
import { useOnlineSearch } from "./online/useOnlineSearch";

const TRACKS_SHOWN = 12;
const ALBUMS_SHOWN = 12;
const ARTISTS_SHOWN = 3;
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

function LocalMatches({ filter }: { filter: Filter }) {
  const typed = useNavigationStore((s) => s.query).trim();
  const query = useDebouncedValue(typed, 200);
  const songs = filter === "All" || filter === "Songs";
  const { data, error, loading } = useLibraryQuery(async () => ({
    query, tracks: query && songs ? await libraryApi.searchTracks(query, filter === "Songs" ? 100 : 8) : [],
  }), [query, filter]);
  const tracks = songs && data?.query === typed ? data.tracks : [];
  const playlists = useLibraryStore((s) => s.playlists);
  const artists = useLibraryStore((s) => s.artists);
  const albums = useLibraryStore((s) => s.albums);
  const matches = filter === "Playlists" || filter === "All" ? playlists.filter((item) => matchesText(typed, item.name)) : [];
  const people = filter === "Artists" || filter === "All" ? artists.filter((item) => matchesText(typed, item.name)) : [];
  const records = filter === "Albums" || filter === "All" ? albums.filter((item) => matchesText(typed, item.title, item.artistName)) : [];
  return (
    <>
      {error && songs && <ErrorNotice title="Could not search your library" message={error} />}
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
    <header className="music-search-header">
      <h1 id="music-search-title">Search</h1>
      <div className="music-search-field">
        <Search size={19} aria-hidden="true" />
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
          placeholder="Songs, artists, albums, and playlists…"
          autoComplete="off"
          spellCheck={false}
        />
        {query && <button className="app-icon-button" type="button" aria-label="Clear search" onClick={() => {
          setQuery("");
          inputRef.current?.focus();
        }}><X size={16} aria-hidden="true" /></button>}
      </div>
    </header>
  );
}

function RecentSearches({ inputRef }: { inputRef: RefObject<HTMLInputElement> }) {
  const terms = useSearchHistory((s) => s.terms);
  const { clear, remove } = useSearchHistory.getState();
  if (!terms.length) {
    return <p role="status" className="text-sm text-fg-dim">Search your library and connected music sources.</p>;
  }
  return (
    <MusicSection title="Recent searches" action={
      <Button variant="ghost" onClick={() => {
        clear();
        inputRef.current?.focus();
      }}>Clear all</Button>
    }>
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
              remove(term);
            }}><X size={16} aria-hidden="true" /></button>
          </li>
        ))}
      </ul>
    </MusicSection>
  );
}

function OnlineMatches({ data, filter }: { data: SearchResults; filter: Filter }) {
  const tracks = filter === "All" || filter === "Songs" ? data.tracks : [];
  const artists = filter === "All" || filter === "Artists" ? data.artists : [];
  const albums = filter === "All" || filter === "Albums" ? data.albums : [];
  if (!tracks.length && !artists.length && !albums.length) {
    return <p role="status" className="text-sm text-fg-dim wrap-anywhere">No online matches for “{data.query}”. Try a different name.</p>;
  }
  return (
    <>
      {(artists.length > 0 || tracks.length > 0) && (
        <div className="music-search-results" data-split={tracks.length > 0 && artists.length > 0 || undefined}>
          {artists.length > 0 && (
            <MusicSection title="Artists" count={artists.length} className="music-artist-rail"
              action={artists.length > ARTISTS_SHOWN && <SeeAll page="artists" />}>
              <div className="music-artist-matches">
                {artists.slice(0, ARTISTS_SHOWN).map((artist, index) => (
                  <div key={artist.key} className={index === 0 ? "music-search-top" : undefined}>
                    <CatalogArtistCard artist={artist} />
                  </div>
                ))}
              </div>
            </MusicSection>
          )}
          {tracks.length > 0 && (
            <MusicSection title="Songs" count={tracks.length}
              action={tracks.length > TRACKS_SHOWN && <SeeAll page="songs" />}>
              <CatalogTrackList tracks={tracks.slice(0, TRACKS_SHOWN)} columns={SEARCH_COLUMNS} presentation="music" hideTitleOnlyHeader />
            </MusicSection>
          )}
        </div>
      )}
      {albums.length > 0 && (
        <MusicSection title="Albums" count={albums.length}
          action={albums.length > ALBUMS_SHOWN && <SeeAll page="albums" />}>
          <div className="music-release-grid">
            {albums.slice(0, ALBUMS_SHOWN).map((album) => <CatalogAlbumCard key={album.key} album={album} />)}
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
  const privateSession = useSettingsStore((s) => s.privateSession);
  const search = useOnlineSearch(filter !== "Playlists");
  useEffect(() => {
    if (!query || privateSession) return;
    const timer = setTimeout(() => useSearchHistory.getState().record(query), 1200);
    return () => clearTimeout(timer);
  }, [query, privateSession]);
  const data = search.data?.query === query ? search.data : null;
  const error = search.query === query ? search.error : null;

  return (
    <div className="music-search" aria-labelledby="music-search-title">
      <SearchInput inputRef={inputRef} />
      <div role="group" aria-label="Search filters" className="music-tabs search-tabs">
        {filters.map((name) => <button key={name} type="button" aria-pressed={name === filter} onClick={() => setFilter(name)}>{name}</button>)}
      </div>
      <PageScroll key={filter} className="music-page music-search-body">
        {query ? (
          <div className="search-matches" onClickCapture={() => useSearchHistory.getState().record(query)}>
            {filter !== "Playlists" && (data ? (
              <>
                <CatalogNotice stale={search.stale} providers={data.providers} onRetry={search.reload} />
                <OnlineMatches data={data} filter={filter} />
              </>
            ) : error ? <ErrorNotice title="Search failed" message={error} onRetry={search.reload} />
              : <MusicLoading label="Searching…" />)}
            <LocalMatches filter={filter} />
          </div>
        ) : <RecentSearches inputRef={inputRef} />}
      </PageScroll>
    </div>
  );
}
