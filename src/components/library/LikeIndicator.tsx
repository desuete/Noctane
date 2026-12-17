import { useState } from "react";
import { Heart } from "lucide-react";
import { create } from "zustand";
import { persist } from "zustand/middleware";
import type { PlayerTrack } from "@/playback/types";
import { libraryApi, errorMessage } from "@/services/libraryApi";
import { toast } from "@/services/toast";
import { useLibraryStore } from "@/store/libraryStore";

// Catalog tracks have provider IDs, separate from the local library's numeric keys.
export const useCatalogLikes = create<{ tracks: PlayerTrack[] }>()(persist((): { tracks: PlayerTrack[] } => ({
  tracks: [],
}), { name: "noctane.catalog-likes" }));

type Props = { localId: number; liked: boolean } | { track: PlayerTrack };

export function LikeIndicator(props: Props) {
  const track = "track" in props ? props.track : null;
  const [busy, setBusy] = useState(false);
  const localId = "localId" in props ? props.localId : track?.source.kind === "local" ? Number(track.id.slice(6)) : null;
  const localLike = useLibraryStore((s) => "liked" in props ? props.liked : localId !== null && s.likedTracks.some((song) => song.id === localId));
  const onlineLike = useCatalogLikes((s) => track?.source.kind === "catalog" && s.tracks.some((song) => song.id === track.id));
  const liked = localLike || onlineLike;
  async function toggle() {
    setBusy(true);
    try {
      if (localId !== null) {
        await libraryApi.setLiked(localId, !liked);
        await useLibraryStore.getState().refresh();
      } else if (track) {
        useCatalogLikes.setState(({ tracks }) => ({
          tracks: liked ? tracks.filter((song) => song.id !== track.id) : [track, ...tracks],
        }));
      }
    } catch (error) {
      toast(`Could not save your likes. ${errorMessage(error)}`, "error");
    } finally {
      setBusy(false);
    }
  }
  return <button type="button" className="transport-control like-button" aria-pressed={liked} data-active={liked || undefined}
    aria-label={liked ? "Liked" : "Like"} title={liked ? "Remove from Liked Songs" : "Add to Liked Songs"} disabled={busy}
    onDoubleClick={(event) => event.stopPropagation()} onClick={(event) => { event.stopPropagation(); void toggle(); }}>
    <Heart size={18} fill={liked ? "currentColor" : "none"} aria-hidden="true" />
  </button>;
}
