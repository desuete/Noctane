import { useState, type ReactNode } from "react";
import { changePlaylist } from "@/components/library/PlaylistEditor";
import { LikeIndicator } from "@/components/library/LikeIndicator";
import { useLibraryStore } from "@/store/libraryStore";
import { libraryApi } from "@/services/libraryApi";
import { toast } from "@/services/toast";
import { ListEnd, ListPlus, MoreHorizontal, ListMusic, Minus } from "lucide-react";
import { Button } from "@/components/ui/Button";
import { Modal } from "@/components/ui/Modal";
import type { PlayerTrack } from "@/playback/types";
import { usePlayerStore } from "@/store/playerStore";

export function TrackQueueMenu({ title, open, onOpen, onClose, getTrack, localId, onRemove, playable = true, children }: {
  children?: ReactNode;
  title: string;
  localId?: number;
  onRemove?: () => void;
  playable?: boolean;
  open: boolean;
  onOpen: () => void;
  onClose: () => void;
  getTrack: () => PlayerTrack | null;
}) {
  const [choosing, setChoosing] = useState(false);
  const playlists = useLibraryStore((s) => open ? s.playlists : null);
  const catalogTrack = open && !localId ? getTrack() : null;
  function enqueue(next: boolean) {
    const track = getTrack();
    if (!track) return;
    const player = usePlayerStore.getState();
    player.addTracks([track], next ? player.index + 1 : undefined);
    toast(next ? "Playing next" : "Added to queue", "success");
  }

  return (
    <>
      <button type="button" data-track-menu className="app-icon-button" aria-label={`Queue actions for ${title}`}
        aria-haspopup="dialog" title="Queue actions" onClick={(event) => {
          event.stopPropagation();
          setChoosing(false);
          onOpen();
        }}>
        <MoreHorizontal size={19} aria-hidden="true" />
      </button>
      {open && (
        <Modal label={`Queue actions for ${title}`} className="track-queue-modal" onClose={() => { setChoosing(false); onClose(); }}>
          {(dismiss) => <div className="track-queue-menu">
            <h2>{title}</h2>
            {children}
            {choosing && localId ? <div className="playlist-picker">
              {playlists?.map((list, index) => <Button variant="ghost" key={list.id} autoFocus={index === 0} onClick={() => {
                void changePlaylist(libraryApi.addToPlaylist(list.id, localId), `Added to ${list.name}`);
                dismiss();
              }}>{list.name}</Button>)}
              {!playlists?.length && <p>Create a playlist in Your Library first.</p>}
            </div> : <>
            {playable && <>
            <Button variant="ghost" data-initial-focus onClick={() => { enqueue(true); dismiss(); }}>
              <ListPlus size={18} aria-hidden="true" /> Play next
            </Button>
            <Button variant="ghost" onClick={() => { enqueue(false); dismiss(); }}>
              <ListEnd size={18} aria-hidden="true" /> Add to queue
            </Button>
            </>}
            {catalogTrack && <div className="flex items-center gap-2"><LikeIndicator track={catalogTrack} />Liked Songs</div>}
            {localId && <Button variant="ghost" onClick={() => setChoosing(true)}><ListMusic size={18} /> Add to playlist</Button>}
            {onRemove && <Button variant="ghost" className="text-danger" onClick={() => { onRemove(); dismiss(); }}><Minus size={18} /> Remove from playlist</Button>}
            </>}
            <Button variant="ghost" onClick={dismiss}>Cancel</Button>
          </div>}
        </Modal>
      )}
    </>
  );
}
