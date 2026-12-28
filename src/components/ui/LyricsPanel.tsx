import { useEffect, useRef, useState } from "react";
import { AudioLines, Mic2, Music2 } from "lucide-react";
import { isTauri } from "@tauri-apps/api/core";
import { TransportButtons } from "@/components/player/TransportControls";
import { libraryApi } from "@/services/libraryApi";
import { getLyrics, lyricsMetadata } from "@/services/lyricsApi";
import type { PlayerTrack } from "@/playback/types";
import { formatDuration } from "@/utils/format";
import { currentTrack, usePlayerStore, useProgressStore } from "@/store/playerStore";
import { Artwork } from "./Artwork";
import { Button } from "./Button";
import { ErrorNotice } from "./ErrorNotice";
import { formatTrackArtists } from "@/utils/trackArtists";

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

export function LyricsPanel({ embedded = false }: { embedded?: boolean }) {
  const track = usePlayerStore(currentTrack);
  return <div className="lyrics-panel">
    {track && !embedded && <div className="lyrics-title">
      <Artwork src={track.artworkSrc} kind="track" className="size-12" />
      <div className="min-w-0"><h2 className="truncate">{track.title}</h2><p className="truncate">{formatTrackArtists(track)}</p></div>
    </div>}
    {track && isTauri() ? <TrackLyrics key={track.id} track={track} /> :
      <div className="lyrics-empty"><Mic2 size={26} /><p>{track ? "No lyrics available" : "Play a song to see its lyrics."}</p></div>}
    {!embedded && <div className="queue-transport"><TransportButtons disabled={!track} /></div>}
  </div>;
}

type Line = { time: number; end?: number | null; words: string };
type Result =
  | { kind: "loading" }
  | { kind: "error" }
  | { kind: "missing" }
  | { kind: "instrumental"; source: string }
  | { kind: "plain"; source: string; text: string }
  | { kind: "synced"; source: string; lines: Line[] };

async function loadLyrics(localId: number | null, metadata: ReturnType<typeof lyricsMetadata>, signal: AbortSignal): Promise<Result> {
  if (localId !== null) {
    const sidecar = await libraryApi.getTrackLyrics(localId);
    signal.throwIfAborted();
    const lines = parseLyrics(sidecar ?? "");
    if (lines.length) return { kind: "synced", source: "Local .lrc file", lines };
  }
  const lyrics = await getLyrics(metadata);
  signal.throwIfAborted();
  if (!lyrics) return { kind: "missing" };
  const source = lyrics.attribution?.trim() || lyrics.provider;
  if (lyrics.instrumental) return { kind: "instrumental", source };
  if (lyrics.syncLevel !== "none") {
    const lines = lyrics.lines
      .filter(line => Number.isFinite(line.startMs) && line.text.trim())
      .map(line => ({ time: line.startMs, end: line.endMs, words: line.text }))
      .sort((a, b) => a.time - b.time);
    if (lines.length) return { kind: "synced", source, lines };
  }
  const text = lyrics.plain?.trim() || lyrics.lines.map(line => line.text).join("\n").trim();
  return text ? { kind: "plain", source, text } : { kind: "missing" };
}

function TrackLyrics({ track }: { track: PlayerTrack }) {
  const [result, setResult] = useState<Result>({ kind: "loading" });
  const [attempt, retry] = useState(0);
  const localId = track.source.kind === "local" && /^local:\d+$/.test(track.id) ? Number(track.id.slice(6)) : null;
  const { title, artist, album, durationMs, isrc, version } = lyricsMetadata(track);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setResult({ kind: "loading" });
    // Let a discarded StrictMode mount exit before issuing any IPC.
    queueMicrotask(async () => {
      if (signal.aborted) return;
      try {
        const next = await loadLyrics(localId, { title, artist, album, durationMs, isrc, version }, signal);
        if (!signal.aborted) setResult(next);
      } catch {
        if (!signal.aborted) setResult({ kind: "error" });
      }
    });
    return () => controller.abort();
  }, [localId, title, artist, album, durationMs, isrc, version, attempt]);

  if (result.kind === "loading") return <div className="lyrics-empty" role="status">
    <AudioLines size={26} aria-hidden="true" /> Finding lyrics…
  </div>;
  if (result.kind === "error") return <ErrorNotice title="Couldn’t load lyrics"
    message="You can keep listening and try again." onRetry={() => retry(n => n + 1)} />;
  if (result.kind === "missing") return <div className="lyrics-empty" role="status">
    <Mic2 size={26} aria-hidden="true" /><p>No lyrics found for this track.</p>
    {track.source.kind === "local" && <p>You can add a matching .lrc file beside the song.</p>}
  </div>;
  return <>
    {result.kind === "instrumental" && <div className="lyrics-empty" role="status">
      <Music2 size={26} aria-hidden="true" /><h3>Instrumental</h3>
    </div>}
    {result.kind === "plain" && <div className="lyrics-lines lyrics-plain" tabIndex={0} dir="auto">{result.text}</div>}
    {result.kind === "synced" && <SyncedLyrics lines={result.lines} />}
    <div className="lyrics-credit">
      <span>{result.kind === "synced" ? "Synced lyrics" : result.kind === "plain" ? "Plain lyrics" : "Source"}</span>
      <span className="truncate">{result.source}</span>
    </div>
  </>;
}

// Find the last start at or before the playhead, including after a backward seek.
function activeLine(lines: Line[], position: number) {
  let low = 0, high = lines.length;
  while (low < high) {
    const mid = Math.floor((low + high) / 2);
    if (lines[mid].time <= position) low = mid + 1;
    else high = mid;
  }
  const end = lines[low - 1]?.end;
  return end != null && position >= end ? null : low - 1;
}

function SyncedLyrics({ lines }: { lines: Line[] }) {
  const current = useProgressStore(s => activeLine(lines, s.positionMs));
  const [follow, setFollow] = useState(true);
  const active = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (follow) active.current?.scrollIntoView?.({ block: current === -1 ? "start" : "center" });
  }, [current, follow]);
  return <div className="lyrics-synced">
    <div className="lyrics-lines" onWheel={() => setFollow(false)} onTouchMove={() => setFollow(false)}
      onKeyDown={event => {
        if (["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End"].includes(event.key)) setFollow(false);
      }}>
      {lines.map(({ time, words }, i) => <button key={i} type="button" dir="auto"
        ref={i === current || (current === -1 && i === 0) ? active : undefined} aria-current={i === current || undefined}
        data-distance={current != null && current >= 0 ? Math.min(4, Math.abs(i - current)) : undefined}
        title={`Seek to ${formatDuration(time)}`} onClick={() => {
          usePlayerStore.getState().seek(time);
          setFollow(true);
        }}>{words}</button>)}
    </div>
    {!follow && <Button className="lyrics-follow" onClick={() => setFollow(true)}>
      <AudioLines size={16} aria-hidden="true" /> Follow lyrics
    </Button>}
  </div>;
}
