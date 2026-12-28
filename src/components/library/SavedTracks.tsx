import { EntityLink } from "./EntityLink";
import { LikeIndicator } from "./LikeIndicator";
import { Artwork } from "@/components/ui/Artwork";
import type { PlayerTrack } from "@/playback/types";
import { usePlayerStore } from "@/store/playerStore";
import { formatDuration } from "@/utils/format";
import { formatTrackArtists } from "@/utils/trackArtists";

export function SavedTracks({ tracks }: { tracks: PlayerTrack[] }) {
  return <ul className="saved-tracks">
    {tracks.map((track) => <li key={track.id}>
      <button type="button" title={track.title} onClick={() => usePlayerStore.getState().playQueue([track], 0)}>
        <Artwork src={track.artworkSrc} kind="track" className="size-11" />
        <span className="truncate">{track.title}</span>
      </button>
      <EntityLink route={track.artistRoute}>{formatTrackArtists(track)}</EntityLink>
      <LikeIndicator track={track} />
      <span>{formatDuration(track.durationMs)}</span>
    </li>)}
  </ul>;
}
