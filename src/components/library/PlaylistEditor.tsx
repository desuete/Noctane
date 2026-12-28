import { useState } from "react";
import { Check, ListPlus, Pencil, Plus } from "lucide-react";
import { Button } from "@/components/ui/Button";
import { Modal } from "@/components/ui/Modal";
import { matchesTrack } from "@/library/search";
import { errorMessage, libraryApi } from "@/services/libraryApi";
import { toast } from "@/services/toast";
import { useLibraryStore } from "@/store/libraryStore";
import { navigate } from "@/store/navigationStore";
import type { Playlist } from "@/types/music";
import { formatTrackArtists } from "@/utils/trackArtists";

export function PlaylistEditor({ playlist }: { playlist?: Playlist }) {
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const label = playlist ? "Edit playlist" : "New playlist";
  async function save(form: FormData, dismiss: () => void) {
    setSaving(true);
    try {
      const id = await libraryApi.savePlaylist(playlist?.id ?? null, String(form.get("name")), String(form.get("description")));
      await useLibraryStore.getState().refresh();
      dismiss();
      if (!playlist) navigate({ page: "playlist", id });
    } catch (error) {
      toast(errorMessage(error), "error");
    } finally {
      setSaving(false);
    }
  }
  return <>
    <Button onClick={() => setOpen(true)}>{playlist ? <Pencil size={15} /> : <Plus size={16} />}{label}</Button>
    {open && <Modal label={label} onClose={() => setOpen(false)}>
      {(dismiss) => <form className="playlist-editor" onSubmit={(event) => {
        event.preventDefault();
        void save(new FormData(event.currentTarget), dismiss);
      }}>
        <h2>{label}</h2>
        <label>Name<input name="name" className="app-input" data-initial-focus required pattern=".*\S.*" maxLength={120} defaultValue={playlist?.name} /></label>
        <label>Description<textarea name="description" className="app-input" maxLength={500} defaultValue={playlist?.description} /></label>
        <div className="flex justify-end gap-2">
          <Button variant="ghost" onClick={dismiss}>Cancel</Button>
          <Button type="submit" variant="primary" disabled={saving}>{playlist ? "Save" : "Create"}</Button>
        </div>
      </form>}
    </Modal>}
  </>;
}

export async function changePlaylist(job: Promise<void>, message: string) {
  try {
    await job;
    await useLibraryStore.getState().refresh();
    toast(message, "success");
  } catch (error) {
    toast(errorMessage(error), "error");
  }
}

export function AddSongs({ playlist }: { playlist: Playlist }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [added, setAdded] = useState<number[]>([]);
  async function add(id: number) {
    try {
      await libraryApi.addToPlaylist(playlist.id, id);
      setAdded((ids) => [...ids, id]);
      await useLibraryStore.getState().refresh();
    } catch (error) {
      toast(errorMessage(error), "error");
    }
  }
  const tracks = useLibraryStore((s) => s.tracks);
  const results = open ? tracks.filter((t) => t.filePath && matchesTrack(t, query)).slice(0, 100) : [];
  return <>
    <Button onClick={() => { setOpen(true); setQuery(""); setAdded([]); }}><ListPlus size={17} />Add songs</Button>
    {open && <Modal label="Add songs" onClose={() => setOpen(false)}>
      {(dismiss) => <div className="playlist-editor">
        <h2>Add to {playlist.name}</h2>
        <input type="search" data-initial-focus aria-label="Find songs" className="app-input" placeholder="Search imported songs" value={query} onChange={(e) => setQuery(e.target.value)} />
        <div className="playlist-picker">
          {results.map((track) => <Button key={track.id} variant="ghost" onClick={() => void add(track.id)}>
            <span className="truncate">{track.title}</span>
            <span className="truncate text-fg-faint">{formatTrackArtists(track)}</span>
            {added.includes(track.id) ? <Check aria-label="Added" size={16} className="ml-auto shrink-0 text-accent" /> :
              <Plus size={16} className="ml-auto shrink-0" />}
          </Button>)}
          {!results.length && <p>{tracks.length ? "No matching songs." : "Import songs from your device to add them here."}</p>}
          {results.length === 100 && <p>Showing the first 100 matches. Refine your search to see more.</p>}
        </div>
        <div className="flex items-center justify-between">
          <span role="status" className="text-sm text-fg-dim">{added.length > 0 && `${added.length} added`}</span>
          <Button onClick={dismiss}>Done</Button>
        </div>
      </div>}
    </Modal>}
  </>;
}
