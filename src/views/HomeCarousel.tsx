import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { TrackQueueMenu } from "@/components/player/TrackQueueMenu";
import { HomeFeedback } from "./HomeFeedback";
import type { Suggestion } from "@/playback/homeRecommendations";
import { ChevronLeft, ChevronRight, Pause, Play } from "lucide-react";
import { EntityLink } from "@/components/library/EntityLink";
import { LikeIndicator } from "@/components/library/LikeIndicator";
import { Artwork } from "@/components/ui/Artwork";
import { usePageArtwork } from "@/components/ui/ArtworkWorkspace";
import { useYtDlpPrefetch } from "@/hooks/useYtDlpPrefetch";
import { formatTrackArtists } from "@/utils/trackArtists";
import type { PlayerTrack } from "@/playback/types";
import { currentTrack, usePlayerStore } from "@/store/playerStore";

export function HomeArtwork({ track, className }: { track: PlayerTrack; className: string }) {
  const [failed, setFailed] = useState<string>();
  const src = track.artworkSrc;
  // The feed often supplies 120px thumbnails. Request the same cover at 2x and retain the original as fallback.
  const large = track.source.kind === "catalog" && track.source.provider === "youtubemusic" && src
    ? src.replace(/^(https:\/\/(?:yt3|lh3)\.googleusercontent\.com\/[\w-]+)=w120-h120-/, "$1=w544-h544-") : src;
  if (!large || large === src || large === failed) return <Artwork src={src} kind="track" className={className} />;
  return <Artwork src={large} kind="track" className={className} onImage={(image) => { if (!image) setFailed(large); }} />;
}

export function playHomeTrack(track: PlayerTrack) {
  const player = usePlayerStore.getState();
  if (currentTrack(player)?.id === track.id) player.toggle();
  else player.playQueue([track], 0);
}

function Cover({ track, distance, playing }: {
  track: PlayerTrack; distance: number; playing: boolean;
}) {
  const side = Math.sign(distance);
  const depth = Math.abs(distance);
  const prefetch = useYtDlpPrefetch(track.source.kind === "catalog" && track.source.provider === "youtubemusic"
    ? track.source.providerId : null);
  const label = `${playing ? "Pause" : "Play"} ${track.title} in carousel`;
  return (
    <button type="button" className="home-cover" aria-label={label} title={label}
      aria-current={distance === 0 || undefined}
      style={{
        "--offset": `${(distance * 150 + side * 90) / 272 * 100}%`,
        "--turn": `${-side * 48}deg`, "--size": side ? 0.78 : 1,
        zIndex: 10 - depth, filter: depth ? `brightness(${1 - depth * 0.22})` : "none",
      } as CSSProperties}
      onPointerEnter={(event) => prefetch.hover(event.pointerType)} onPointerLeave={prefetch.leave}
      onFocus={(event) => prefetch.focus(event.currentTarget)} onBlur={prefetch.blur}
      onClick={() => { prefetch.cancel(); playHomeTrack(track); }}>
      <HomeArtwork track={track} className="home-cover-face" />
      {distance === 0 && <span className="home-play" aria-hidden="true">
        {playing ? <Pause fill="currentColor" /> : <Play fill="currentColor" />}
      </span>}
    </button>
  );
}

export function HomeCarousel({ tracks, suggestions, mixes, allowed }: {
  allowed: (track: PlayerTrack) => boolean;
  tracks: PlayerTrack[]; suggestions: Map<string, Suggestion>; mixes?: (close: () => void) => ReactNode;
}) {
  const [menu, setMenu] = useState(false);
  const close = () => setMenu(false);
  const current = usePlayerStore(currentTrack);
  const status = usePlayerStore((s) => s.status);
  const flow = useRef<HTMLDivElement>(null);
  const drag = useRef({ id: -1, x: 0, moved: false });
  const wheelTime = useRef(-Infinity);
  const count = tracks.length;
  const half = Math.floor(count / 2);
  // A strip temporarily takes the front slot without moving the other five covers.
  const at = tracks.findIndex((track) => track.id === current?.id);
  const last = useRef(0);
  useEffect(() => { if (at >= 0) last.current = at; }, [at]);
  const index = at >= 0 ? at : Math.min(last.current, count - 1);
  const selected = current && allowed(current) ? current : tracks[index];
  usePageArtwork(current ? null : selected.artworkSrc);

  function step(direction: number, focus = false) {
    if (count < 2) return;
    const next = (index + direction + count) % count;
    if (focus) flow.current?.querySelectorAll<HTMLButtonElement>(".home-cover")[next].focus({ preventScroll: true });
    playHomeTrack(tracks[next]);
  }

  useEffect(() => {
    const node = flow.current!;
    function wheel(event: WheelEvent) {
      if (count < 2 || event.ctrlKey || Math.abs(event.deltaX) <= Math.abs(event.deltaY)) return;
      event.preventDefault();
      if (event.timeStamp - wheelTime.current > 300) {
        wheelTime.current = event.timeStamp;
        step(Math.sign(event.deltaX));
      }
    }
    node.addEventListener("wheel", wheel, { passive: false });
    return () => node.removeEventListener("wheel", wheel);
  }, [step]);

  return (
    <section className="home-carousel" aria-label="Cover carousel" aria-roledescription="carousel"
      data-playing={status === "playing"}>
      <div className="home-flow" ref={flow}
        onKeyDown={(event) => {
          if (event.altKey || event.ctrlKey || event.metaKey || count < 2) return;
          if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
          event.preventDefault();
          step(event.key === "ArrowRight" ? 1 : -1, true);
        }}
        onPointerDown={(event) => {
          if (event.button !== 0 || !event.isPrimary) return;
          drag.current = { id: event.pointerId, x: event.clientX, moved: false };
          const target = (event.target as Element).closest("button") ?? event.currentTarget;
          target.setPointerCapture(event.pointerId);
        }}
        onPointerMove={(event) => {
          const pointer = drag.current;
          if (pointer.id !== event.pointerId || count < 2) return;
          const dx = event.clientX - pointer.x;
          if (Math.abs(dx) <= 35) return;
          pointer.x = event.clientX;
          pointer.moved = true;
          step(-Math.sign(dx));
        }}
        onLostPointerCapture={() => { drag.current.id = -1; }}
        onClickCapture={(event) => {
          if (drag.current.moved && event.detail) {
            event.stopPropagation();
            event.preventDefault();
            drag.current.moved = false;
          }
        }}>
        {tracks.map((track, i) => <Cover key={track.id} track={i === index ? selected : track}
          distance={(i - index + count + half) % count - half}
          playing={i === index && selected.id === current?.id && (status === "playing" || status === "loading")} />)}
      </div>
      {count > 1 && <>
        <button type="button" className="home-turn" aria-label="Previous cover" onClick={() => step(-1)}><ChevronLeft /></button>
        <button type="button" className="home-turn" aria-label="Next cover" onClick={() => step(1)}><ChevronRight /></button>
      </>}
      <div className="home-caption" aria-live="polite" aria-atomic="true">
        <h1 key={selected.id} title={selected.title}>{selected.title}</h1>
        <div className="home-credit" key={`credit:${selected.id}`}>
          <EntityLink route={selected.artistRoute}>{formatTrackArtists(selected)}</EntityLink>
          <span className="home-love" onClickCapture={(e) => e.currentTarget.classList.add("home-sparks")}>
            <LikeIndicator track={selected} />
            {Array.from({ length: 10 }, (_, n) => <i key={n} aria-hidden="true" style={{ rotate: `${36 * n}deg` }} />)}
          </span>
          <TrackQueueMenu title={selected.title} open={menu} onOpen={() => setMenu(true)} onClose={close}
            localId={selected.source.kind === "local" ? Number(selected.id.slice(6)) : undefined} getTrack={() => selected}>
            <HomeFeedback track={selected} suggestion={suggestions.get(selected.id)} close={close} />
            {mixes?.(close)}
          </TrackQueueMenu>
        </div>
      </div>
      <div className="home-equalizer" aria-hidden="true">
        {Array.from({ length: 7 }, (_, n) => <i key={n} style={{ animationDelay: `${-n * 0.23}s` }} />)}
      </div>
    </section>
  );
}
