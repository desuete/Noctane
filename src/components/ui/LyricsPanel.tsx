import { useEffect, useMemo, useRef } from "react";
import { Mic2 } from "lucide-react";
import { isTauri } from "@tauri-apps/api/core";
import { TransportButtons } from "@/components/player/TransportControls";
import { useLibraryQuery } from "@/hooks/useLibraryQuery";
import { libraryApi } from "@/services/libraryApi";
import { currentTrack, usePlayerStore, useProgressStore } from "@/store/playerStore";
import { Artwork } from "./Artwork";

export function parseLyrics(text: string) {
  const offset = Number(text.match(/\[offset:([+-]?\d+)\]/i)?.[1] ?? 0);
  return text.split(/\r?\n/).flatMap((line) => {
    const stamps = /\[(\d{1,3}):([0-5]\d(?:\.\d{1,3})?)\]/g;
    const words = line.replace(stamps, "").trim();
    if (!words) return [];
    return Array.from(line.matchAll(stamps), ([, minutes, seconds]) => ({
      time: Math.max(0, Math.round((Number(minutes) * 60 + Number(seconds)) * 1000) - offset),
      words,
    }));
  }).sort((a, b) => a.time - b.time);
}

export function LyricsPanel() {
  const track = usePlayerStore(currentTrack);
  const local = track?.source.kind === "local";
  return <div className="lyrics-panel">
    {track && <div className="lyrics-title">
      <Artwork src={track.artworkSrc} kind="track" className="size-12" />
      <div className="min-w-0"><h2 className="truncate">{track.title}</h2><p className="truncate">{track.artistName}</p></div>
    </div>}
    {local && isTauri() ? <LocalLyrics key={track.id} id={Number(track.id.slice(6))} /> :
      <div className="lyrics-empty"><Mic2 size={26} /><p>{track ? "No lyrics available" : "Play a song to see its lyrics."}</p></div>}
    <div className="queue-transport"><TransportButtons disabled={!track} /></div>
  </div>;
}

function LocalLyrics({ id }: { id: number }) {
  const { data, error, loading } = useLibraryQuery(() => libraryApi.getTrackLyrics(id), [id]);
  const lines = useMemo(() => parseLyrics(data ?? ""), [data]);
  const current = useProgressStore((s) => {
    const next = lines.findIndex((line) => line.time > s.positionMs);
    return (next < 0 ? lines.length : next) - 1;
  });
  const active = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    active.current?.scrollIntoView({ block: "center" });
  }, [current]);
  if (loading) return <p className="lyrics-empty" role="status">Reading lyrics…</p>;
  if (error) return <p className="lyrics-empty" role="alert">Couldn’t read this song’s lyrics.</p>;
  if (!lines.length) return <div className="lyrics-empty">
    <Mic2 size={26} /><h3>No synced lyrics available</h3>
    <p>Place a timed .lrc file with the same name beside the song, then reopen Lyrics.</p>
  </div>;
  return <div className="lyrics-lines">
    {lines.map(({ time, words }, i) => <button key={i} type="button" ref={i === current ? active : undefined}
      aria-current={i === current || undefined} onClick={() => usePlayerStore.getState().seek(time)}>{words}</button>)}
  </div>;
}
