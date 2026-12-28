import { Heart, ListMusic, Mic2, Maximize2 } from "lucide-react";
import { useLayoutEffect, useRef } from "react";
import { Artwork } from "@/components/ui/Artwork";
import { EntityLink } from "@/components/library/EntityLink";
import { SoundcloudAttribution } from "@/components/catalog/badges";
import { formatTrackArtists } from "@/utils/trackArtists";
import { audioLevels, currentTrack, usePlayerStore, useProgressStore } from "@/store/playerStore";
import { useSettingsStore } from "@/store/settingsStore";
import { ControlButton, ProgressBar, TransportButtons, VolumeControl } from "@/components/player/TransportControls";
import { TrackActions } from "@/components/player/TrackActions";

function PlaybackWaves({ trackId }: { trackId?: string }) {
  const crests = useRef<SVGGElement>(null);
  const status = usePlayerStore((s) => s.finished ? "idle" : s.status);
  const reduceMotion = useSettingsStore((s) => s.reduceMotion);
  const { positionMs, durationMs } = useProgressStore();
  // The seek position only moves the crests horizontally.
  const progress = durationMs > 0 ? Math.min(positionMs / durationMs, 1) : 0;

  const active = status === "playing" || status === "paused";
  useLayoutEffect(() => {
    crests.current!.querySelectorAll("path").forEach((path) => path.style.removeProperty("--height"));
  }, [trackId, active]);

  useLayoutEffect(() => {
    if (!trackId || status !== "playing" || reduceMotion) return;
    const group = crests.current!;
    const motion = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    const paths = Array.from(group.querySelectorAll("path"));
    const heights = paths.map((path) => Number(path.style.getPropertyValue("--height")) || 1);
    let frame = 0;
    let timeout: number;
    let previous = 0;
    let target = 0;

    function draw(now: number) {
      frame = 0;
      if (motion?.matches || document.hidden) return;
      const elapsed = Math.max(0, now - previous);
      previous = now;
      let moving = false;
      paths.forEach((path, i) => {
        const difference = target - heights[i];
        if (Math.abs(difference) < 0.001) return;
        // A faster attack than release keeps transients visible between audio clock ticks.
        const tau = difference > 0 ? 45 + i * 22 : 145 + i * 55;
        heights[i] += difference * (1 - Math.exp(-elapsed / tau));
        path.style.setProperty("--height", heights[i].toFixed(3));
        moving = true;
      });
      if (moving) frame = requestAnimationFrame(draw);
    }

    group.dataset.waiting = "";
    const unsubscribe = audioLevels.subscribe(({ db }) => {
      if (db === null || motion?.matches || document.hidden) return;
      clearTimeout(timeout);
      timeout = window.setTimeout(() => {
        cancelAnimationFrame(frame);
        frame = 0;
        group.dataset.waiting = "";
      }, 650);
      target = 0.25 + 0.75 * Math.max(0, Math.min(1, (db + 48) / 45));
      if (!frame) {
        delete group.dataset.waiting;
        previous = performance.now();
        frame = requestAnimationFrame(draw);
      }
    });
    return () => {
      unsubscribe();
      clearTimeout(timeout);
      cancelAnimationFrame(frame);
      delete group.dataset.waiting;
    };
  }, [trackId, status, reduceMotion]);

  return (
    <svg className="transport-waves" aria-hidden="true" viewBox="0 0 1000 100" preserveAspectRatio="none">
      <defs>
        <radialGradient id="transport-crest" cy="0" r=".55" gradientTransform="scale(1 1.9)">
          <stop stopColor="currentColor" stopOpacity=".26" />
          <stop offset=".32" stopColor="currentColor" stopOpacity=".22" />
          <stop offset="1" stopColor="currentColor" stopOpacity="0" />
        </radialGradient>
      </defs>
      <g ref={crests} fill="url(#transport-crest)">
        <path d="M454 100C504 100 486 3 576 3S698 89 836 100Z" opacity=".55"
          style={{ transform: `translateX(${-10 * progress}%)` }} />
        <path d="M120 100C162 100 198 21 264 21S346 87 450 100Z" opacity=".8"
          style={{ transform: `translateX(${9 * progress}%)` }} />
        <path d="M560 100C634 100 672 7 740 7S830 100 852 100Z"
          style={{ transform: `translateX(${-7 * progress}%)` }} />
      </g>
    </svg>
  );
}

export function PlayerBar({ onOpenNowPlaying, onToggleQueue, queueOpen, onLyrics, lyricsOpen }: {
  onOpenNowPlaying: () => void;
  onToggleQueue: () => void;
  queueOpen: boolean;
  onLyrics?: () => void;
  lyricsOpen?: boolean;
}) {
  const track = usePlayerStore(currentTrack);
  const error = usePlayerStore((s) => s.error);

  return (
    <footer className="app-transport" aria-label="Playback controls">
        <PlaybackWaves trackId={track?.id} />
        <div className="transport-track">
          <button type="button" className="transport-open" onClick={onOpenNowPlaying} aria-label="Open Now Playing" title="Open Now Playing">
            <Artwork src={track?.artworkSrc} kind="track" className="transport-cover" />
            <span className="transport-expand" aria-hidden="true"><Maximize2 size={17} /></span>
          </button>
          <div className="transport-track-copy">
            <button type="button" onClick={onOpenNowPlaying} className="transport-title" title={track?.title ?? "Open Now Playing"}>
              {track?.title ?? "Nothing playing"}
            </button>
            {track && (
              <div className="transport-credit">
                <EntityLink route={track.artistRoute}>{formatTrackArtists(track)}</EntityLink>
                {track.source.kind === "catalog" && track.source.provider === "soundcloud" && (
                  <SoundcloudAttribution href={track.externalUrl} className="shrink-0" />
                )}
              </div>
            )}
          </div>
          {track ? <TrackActions track={track} /> : (
            <button type="button" className="transport-control" aria-label="Like" disabled>
              <Heart size={23} aria-hidden="true" />
            </button>
          )}
        </div>
        <div className="transport-main">
          <TransportButtons disabled={!track} />
          {error ? (
            <div role="alert" className="transport-error truncate text-center text-danger" title={error}>{error}</div>
          ) : <ProgressBar disabled={!track} />}
        </div>
        <div className="transport-utilities">
          <VolumeControl />
          {onLyrics && <ControlButton label="Lyrics" onClick={onLyrics} expanded={lyricsOpen}><Mic2 size={18} aria-hidden="true" /></ControlButton>}
          <ControlButton label="Queue" onClick={onToggleQueue} expanded={queueOpen}>
            <ListMusic size={19} aria-hidden="true" />
          </ControlButton>
          <ControlButton label="Expand Now Playing" onClick={onOpenNowPlaying}>
            <Maximize2 size={18} aria-hidden="true" />
          </ControlButton>
        </div>
      </footer>
  );
}
