import { LikeIndicator } from "@/components/library/LikeIndicator";
import { ShareButton } from "@/components/ui/ShareButton";
import type { PlayerTrack } from "@/playback/types";
import { formatTrackArtists } from "@/utils/trackArtists";


export function TrackActions({ track }: { track: PlayerTrack }) {
  return (
    <div className="transport-track-actions" role="group" aria-label="Track actions">
      <LikeIndicator track={track} />
      <ShareButton kind="track" id={track.id} title={track.title} sub={formatTrackArtists(track)}
        artworkUrl={track.artworkSrc} className="transport-control transport-share" />
    </div>
  );
}
