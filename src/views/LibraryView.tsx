import { PlaylistEditor } from "@/components/library/PlaylistEditor";
import { useMemo, useState } from "react";
import { Disc3, Grid, List, Music, Users } from "lucide-react";
import { AlbumCard, ArtistCard, Card } from "@/components/library/Cards";
import { CollectionFilter, CollectionHeader, PlaylistCollection } from "@/components/library/CollectionBrowse";
import { VirtualTrackList } from "@/components/library/VirtualTrackList";
import { EmptyState } from "@/components/ui/EmptyState";
import { PageScroll } from "@/components/ui/Layout";
import { MusicLoading, MusicSection } from "@/components/ui/MusicPage";
import { matchesText, matchesTrack, UNKNOWN_ARTIST } from "@/library/search";
import { useTrackSort } from "@/library/trackSort";
import { useLibraryStore } from "@/store/libraryStore";
import { navigate, useNavigationStore } from "@/store/navigationStore";
import type { Track } from "@/types/music";
import { downloadDir } from "@tauri-apps/api/path";
import { useSettingsStore } from "@/store/settingsStore";
import { useLibraryQuery } from "@/hooks/useLibraryQuery";
import { ErrorNotice } from "@/components/ui/ErrorNotice";
import { ImportMusicButton, LibraryGate } from "./LibraryGate";

const collections = ["Albums", "Artists", "Playlists", "Songs", "Liked Songs", "Downloads"] as const;
type Collection = typeof collections[number];

export function LibraryView() {
  return (
    <LibraryGate collection>
      <LibraryContent />
    </LibraryGate>
  );
}

function LibraryContent() {
  const [collection, setCollection] = useState<Collection>("Albums");
  const [layout, setLayout] = useState<"grid" | "list">("grid");
  const [sortBy, setSortBy] = useState("name");
  const query = useNavigationStore((state) => state.query).trim();
  const isTracks = collection === "Songs" || collection === "Downloads";
  const switchCollection = (next: Collection) => {
    if (next === "Liked Songs") return navigate({ page: "liked" });
    setSortBy(next === "Playlists" ? "recent" : "name");
    setCollection(next);
  };

  return (
    <div className="collection-page">
      <div className="collection-chrome">
        <CollectionHeader title="Your Library"><div className="flex gap-2"><PlaylistEditor /><ImportMusicButton /></div></CollectionHeader>
        <div className="music-tabs" role="group" aria-label="Library collections">
          {collections.map((name) => (
            <button type="button" key={name} onClick={() => switchCollection(name)} aria-pressed={collection === name}>{name}</button>
          ))}
        </div>
        <div className="collection-toolbar">
          <CollectionFilter label="Filter library" />
          {!isTracks && <select className="app-input" aria-label="Sort library" value={sortBy} onChange={(e) => setSortBy(e.target.value)}>
            <option value="name">Name A–Z</option>
            {collection === "Albums" && <><option value="artist">Artist</option><option value="year">Newest release</option></>}
            {collection === "Artists" && <option value="songs">Most songs</option>}
            {collection === "Playlists" && <option value="recent">Recently updated</option>}
          </select>}
          {collection === "Albums" && (
            <div className="collection-layout" role="group" aria-label="Album layout">
              <button type="button" aria-pressed={layout === "grid"} aria-label="Grid view" title="Grid view" onClick={() => setLayout("grid")}><Grid size={17} aria-hidden="true" /></button>
              <button type="button" aria-pressed={layout === "list"} aria-label="List view" title="List view" onClick={() => setLayout("list")}><List size={17} aria-hidden="true" /></button>
            </div>
          )}
        </div>
      </div>
      {isTracks ? (
        collection === "Downloads" ? <DownloadedMusic query={query} /> : <AllSongs query={query} />
      ) : (
        <PageScroll key={collection} className="music-page collection-page-scroll">
          {collection === "Playlists" && <Playlists query={query} sortBy={sortBy} />}
          {collection === "Artists" && <Artists query={query} sortBy={sortBy} />}
          {collection === "Albums" && <Albums query={query} sortBy={sortBy} layout={layout} />}
        </PageScroll>
      )}
    </div>
  );
}

interface BrowseProps {
  query: string;
  sortBy: string;
}

function Albums({ query, sortBy, layout }: BrowseProps & { layout: "grid" | "list" }) {
  const albums = useLibraryStore((state) => state.albums);
  const visible = useMemo(() => albums.filter((album) => matchesText(query, album.title, album.artistName))
    .sort((a, b) => (sortBy === "year" ? (b.year ?? 0) - (a.year ?? 0) :
      sortBy === "artist" ? (a.artistName ?? "").localeCompare(b.artistName ?? "") : 0) || a.title.localeCompare(b.title)), [albums, sortBy, query]);
  if (!visible.length) {
    return <EmptyState icon={Disc3} title={albums.length ? "No matching albums" : "No albums yet"}
      description={albums.length ? `Nothing matches “${query}”.` : "Albums appear when you import music with album tags."} />;
  }
  return (
    <div className={layout === "grid" ? "music-release-grid collection-grid" : "collection-album-list"}>
      {visible.map((album) => {
        if (layout === "grid") return <AlbumCard key={album.id} album={album} />;
        const artist = album.artistName ?? UNKNOWN_ARTIST;
        return <Card key={album.id} inlineMetadata route={{ page: "album", id: album.id }} title={album.title}
          kind="album" artworkPath={album.artworkPath} subtitle={album.year ? `${artist} · ${album.year}` : artist} />;
      })}
    </div>
  );
}

function Artists({ query, sortBy }: BrowseProps) {
  const artists = useLibraryStore((state) => state.artists);
  const visible = useMemo(() => artists.filter((artist) => matchesText(query, artist.name))
    .sort((a, b) => (sortBy === "songs" ? b.trackCount - a.trackCount : 0) || a.name.localeCompare(b.name)), [artists, sortBy, query]);
  if (!visible.length) {
    return <EmptyState icon={Users} title={artists.length ? "No matching artists" : "No artists yet"}
      description={artists.length ? `Nothing matches “${query}”.` : "Artists appear when you import music with artist tags."} />;
  }
  return (
    <div className="music-release-grid collection-grid collection-artist-grid">
      {visible.map((artist) => <ArtistCard key={artist.id} artist={artist} />)}
    </div>
  );
}

function Playlists({ query, sortBy }: BrowseProps) {
  const playlists = useLibraryStore((state) => state.playlists);
  const ordered = useMemo(() => sortBy === "recent" ? playlists : [...playlists].sort((a, b) => a.name.localeCompare(b.name)), [playlists, sortBy]);
  return <PlaylistCollection playlists={ordered} query={query} />;
}

function AllSongs({ query }: { query: string }) {
  const tracks = useLibraryStore((state) => state.tracks);
  return <LibraryTracks tracks={tracks} query={query} />;
}

function LibraryTracks({ tracks, query, title = "Songs" }: { tracks: Track[]; query: string; title?: string }) {
  const visible = useMemo(() => query ? tracks.filter((track) => matchesTrack(track, query)) : tracks, [tracks, query]);
  const { sorted, sort, toggleSort } = useTrackSort(visible);
  return (
    <MusicSection title={title} count={visible.length} className="collection-track-section">
      {visible.length > 0 ? (
        <VirtualTrackList tracks={sorted} sort={sort} onSort={toggleSort} presentation="music" label={title} />
      ) : (
        <EmptyState icon={Music} title={tracks.length ? "No matching songs" : "No songs yet"} description={tracks.length ? `Nothing matches “${query}”.` : "Import music to fill your song collection."} />
      )}
    </MusicSection>
  );
}

function DownloadedMusic({ query }: { query: string }) {
  const chosen = useSettingsStore((s) => s.downloadsFolder);
  const { data: folder, error, loading } = useLibraryQuery(() => chosen ? Promise.resolve(chosen) : downloadDir(), [chosen]);
  const tracks = useLibraryStore((s) => s.tracks);
  const downloads = useMemo(() => {
    if (!folder) return [];
    const prefix = folder.replace(/[\\/]+$/, "") + (folder.includes("\\") ? "\\" : "/");
    return tracks.filter((track) => track.filePath?.startsWith(prefix));
  }, [tracks, folder]);
  if (loading) return <MusicLoading label="Checking Downloads…" />;
  if (error || !folder) return <ErrorNotice title="Downloads folder unavailable" message={error ?? "Choose a music folder to import files."} />;
  return downloads.length ? <LibraryTracks tracks={downloads} title="Downloads" query={query} /> :
    <EmptyState icon={Music} title="No music from Downloads yet" description={`Import songs from ${folder} to listen to them here. You can change the folder in Settings.`} />;
}
