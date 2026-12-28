import { useMemo, useState } from "react";
import { useCatalogLikes } from "@/components/library/LikeIndicator";
import { SavedTracks } from "@/components/library/SavedTracks";
import { Heart } from "lucide-react";
import { CollectionFilter } from "@/components/library/CollectionBrowse";
import { VirtualTrackList } from "@/components/library/VirtualTrackList";
import { EmptyState } from "@/components/ui/EmptyState";
import { MusicDetailHeader, MusicSection } from "@/components/ui/MusicPage";
import { matchesText, matchesTrack } from "@/library/search";
import { useTrackSort } from "@/library/trackSort";
import { localQueue } from "@/playback/sources";
import { useLibraryStore } from "@/store/libraryStore";
import { useNavigationStore } from "@/store/navigationStore";
import { pluralize } from "@/utils/format";
import { LibraryGate } from "./LibraryGate";
import { PlaybackActions } from "./PlaybackActions";

export function LikedView() {
  return (
    <LibraryGate collection>
      <LikedContent />
    </LibraryGate>
  );
}

function LikedContent() {
  const liked = useLibraryStore((state) => state.likedTracks);
  const query = useNavigationStore((state) => state.query).trim();
  const catalog = useCatalogLikes((s) => s.tracks);
  const [source, setSource] = useState<"local" | "online">("local");
  const online = catalog.length > 0 && (source === "online" || liked.length === 0);
  const count = catalog.length + liked.length;
  const filtered = useMemo(() => catalog.filter((song) => matchesText(query, song.title, song.artistName, song.albumTitle)), [catalog, query]);
  const visible = useMemo(() => query ? liked.filter((track) => matchesTrack(track, query)) : liked, [liked, query]);
  const { sorted, sort, toggleSort } = useTrackSort(visible);
  const playerTracks = useMemo(() => localQueue(sorted), [sorted]);
  return (
    <div className="collection-page collection-liked">
      <div className="collection-chrome">
        <MusicDetailHeader
          kind="liked"
          title="Liked Songs"
          cover={<div className="music-detail-cover liked-cover" aria-hidden="true"><Heart /></div>}
          metadata={<span>{pluralize(count, "song")}</span>}
          actions={<PlaybackActions context={{ kind: "playlist", title: "Liked Songs", route: { page: "liked" } }} tracks={online ? filtered : playerTracks} emptyReason="No liked songs to play" />}
        />
        {!!catalog.length && !!liked.length && <div className="music-tabs" role="group" aria-label="Liked music source">
          <button type="button" aria-pressed={!online} onClick={() => setSource("local")}>Local files</button>
          <button type="button" aria-pressed={online} onClick={() => setSource("online")}>Online</button>
        </div>}
      </div>
      <MusicSection title="Songs" count={query ? (online ? filtered : sorted).length : undefined} className="collection-track-section" action={count > 0 && <CollectionFilter label="Filter liked songs" />}>
        {online && filtered.length ? <SavedTracks tracks={filtered} /> : !online && sorted.length > 0 ? (
          <VirtualTrackList tracks={sorted} sort={sort} onSort={toggleSort} presentation="music" label="Liked tracks" />
        ) : (
          <EmptyState icon={Heart} title={count ? "No matching songs" : "No liked songs yet"} description={count ? `Nothing matches “${query}”.` : "Select the heart on a song or in the player to save it here."} />
        )}
      </MusicSection>
    </div>
  );
}
