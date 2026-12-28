import { Play, Shuffle } from "lucide-react";
import { Button } from "@/components/ui/Button";
import type { PlaybackContext, PlayerTrack } from "@/playback/types";
import { usePlayerStore } from "@/store/playerStore";

/**
 * Play / Shuffle for a list of tracks (album, artist, playlist). Disabled, with an
 * explanation, when nothing in the list can be played.
 */
export function PlaybackActions({ tracks, context, emptyReason }: { tracks: PlayerTrack[]; context: PlaybackContext; emptyReason?: string }) {
  const { playQueue } = usePlayerStore.getState();
  const disabled = tracks.length === 0;
  return (
    <div className="flex gap-3" title={disabled ? (emptyReason ?? "Nothing here can be played") : undefined}>
      <Button variant="primary" disabled={disabled} onClick={() => playQueue(tracks, 0, { context })}>
        <Play className="h-4 w-4 fill-current" />
        Play
      </Button>
      <Button disabled={disabled} onClick={() => playQueue(tracks, 0, { shuffle: true, context })}>
        <Shuffle className="h-4 w-4" />
        Shuffle
      </Button>
    </div>
  );
}
