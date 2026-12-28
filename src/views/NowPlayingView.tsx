import { useCallback, useEffect, useRef, useState } from "react";
import { Captions, ChevronDown, Ellipsis, MonitorSpeaker, Music2, SlidersVertical } from "lucide-react";
import { openCommandPalette } from "@/components/layout/CommandPalette";
import { TitleBar } from "@/components/layout/TitleBar";
import { Artwork } from "@/components/ui/Artwork";
import { Button } from "@/components/ui/Button";
import { dismissSurface, Modal } from "@/components/ui/Modal";
import { NoctaneMark } from "@/components/ui/NoctaneMark";
import { ShareButton } from "@/components/ui/ShareButton";
import { EntityLink } from "@/components/library/EntityLink";
import { LikeIndicator } from "@/components/library/LikeIndicator";
import { SoundcloudAttribution } from "@/components/catalog/badges";
import { QueueTabs } from "@/components/queue/QueueDrawer";
import { TrackQueueMenu } from "@/components/player/TrackQueueMenu";
import { ControlButton, ProgressBar, TransportButtons, VolumeControl } from "@/components/player/TransportControls";
import { useNativePreference } from "@/components/settings/useNativePreference";
import { settingsApi } from "@/services/settingsApi";
import { formatTrackArtists } from "@/utils/trackArtists";
import { currentTrack, usePlayerStore } from "@/store/playerStore";

// Sample the most common color group on the thumbnail, never the full-size cover.
function tintCover(ctx: CanvasRenderingContext2D) {
  const { width, height } = ctx.canvas;
  let pixels: Uint8ClampedArray;
  try {
    pixels = ctx.getImageData(0, 0, width, height).data;
  } catch {
    // Cross-origin artwork permits drawing but not pixel access. Use its average tint.
    ctx.drawImage(ctx.canvas, 0, 0, 1, 1);
    ctx.globalAlpha = .18;
    ctx.drawImage(ctx.canvas, 0, 0, 1, 1, 0, 0, width, height);
    return;
  }
  const counts = new Uint16Array(8 * 8 * 8);
  let most = 0, swatch = 0;
  for (let i = 0; i < pixels.length; i += 4) {
    if (pixels[i + 3] < 128) continue;
    const r = pixels[i], g = pixels[i + 1], b = pixels[i + 2];
    const group = (r >> 5) * 64 + (g >> 5) * 8 + (b >> 5);
    if (++counts[group] > most) {
      most = counts[group];
      swatch = i;
    }
  }
  if (!most) return;
  ctx.fillStyle = `rgb(${pixels[swatch]} ${pixels[swatch + 1]} ${pixels[swatch + 2]} / .16)`;
  ctx.fillRect(0, 0, width, height);
}

function Cover({ src }: { src: string | null }) {
  const background = useRef<HTMLDivElement>(null);
  const displayed = useRef<string | null>();
  const update = useCallback((image: HTMLImageElement | null) => {
    const host = background.current;
    const key = image ? src : null;
    if (!host || displayed.current === key) return;
    const layer = document.createElement("canvas");
    if (image) {
      const scale = 96 / Math.max(image.naturalWidth, image.naturalHeight);
      layer.width = Math.max(1, Math.round(image.naturalWidth * scale));
      layer.height = Math.max(1, Math.round(image.naturalHeight * scale));
      const ctx = layer.getContext("2d");
      if (!ctx) return;
      ctx.imageSmoothingQuality = "high";
      ctx.drawImage(image, 0, 0, layer.width, layer.height);
      tintCover(ctx);
    }
    displayed.current = key;
    // Keep the outgoing layer mounted so its fade doesn't restart.
    layer.addEventListener("animationend", () => layer.previousElementSibling?.remove(), { once: true });
    host.append(layer);
  }, [src]);

  return <>
    <div ref={background} className="now-playing-background" aria-hidden="true" />
    <Artwork key={src} src={src} kind="track" className="now-playing-cover" onImage={update} />
  </>;
}

type AudioOption = "equalizer" | "outputDevice";

const equalizerPresets = async () => [
  { name: "flat", description: "Flat" },
  { name: "bass", description: "Bass boost" },
  { name: "treble", description: "Treble boost" },
];

async function outputDevices() {
  const devices = await settingsApi.audioDevices();
  return [{ name: "auto", description: "System default" }, ...devices.filter(device => device.name !== "auto")];
}

function AudioOptions({ option, onClose }: { option: AudioOption; onClose: () => void }) {
  const audio = useNativePreference(settingsApi.audio);
  const equalizer = option === "equalizer";
  const choices = useNativePreference(equalizer ? equalizerPresets : outputDevices);
  const label = equalizer ? "Equalizer" : "Output device";
  const error = audio.error ?? choices.error;
  return <Modal label={label} onClose={onClose} className="track-queue-modal">
    {(dismiss) => <div className="track-queue-menu">
      <h2>{label}</h2>
      {choices.value?.map(({ name, description }) => (
        <Button key={name} variant="ghost" aria-pressed={audio.value?.[option] === name}
          disabled={!audio.value || audio.saving}
          onClick={() => void audio.save(() => settingsApi.saveAudio({ [option]: name }))}>
          {description}
        </Button>
      ))}
      {error && <p role="alert">{error}</p>}
      <Button onClick={dismiss}>Done</Button>
    </div>}
  </Modal>;
}

export function NowPlayingView({ onClose }: { onClose: () => void }) {
  const track = usePlayerStore(currentTrack);
  const error = usePlayerStore((s) => s.error);
  const nativeAudio = usePlayerStore((s) => s.engine === "mpv");
  const [tab, setTab] = useState<"lyrics" | "queue">("lyrics");
  const [option, setOption] = useState<AudioOption | null>(null);
  const [menuOpen, setMenuOpen] = useState(false);
  const stage = useRef<HTMLElement>(null);
  const dismiss = () => dismissSurface(stage.current, onClose);
  const backRef = useRef<HTMLButtonElement>(null);

  useEffect(() => setMenuOpen(false), [track?.id]);
  useEffect(() => {
    backRef.current?.focus({ preventScroll: true });
    return () => document.querySelector<HTMLElement>(".transport-open")?.focus({ preventScroll: true });
  }, []);

  const format = track?.source.kind === "local"
    ? track.source.filePath.match(/\.(mp3|flac|wav|m4a|ogg|opus|aac|aiff|alac)$/i)?.[1].toUpperCase()
    : null;

  return (
    <section ref={stage} tabIndex={-1} className="now-playing-view" aria-labelledby="now-playing-heading"
      onKeyDown={(event) => {
        if (event.key === "Escape" && !event.defaultPrevented) dismiss();
      }}>
      <div className="now-playing-header" data-tauri-drag-region>
        <div className="now-playing-brand" translate="no"><NoctaneMark />Noctane</div>
        <button type="button" ref={backRef} className="now-playing-back" onClick={dismiss}
          aria-label="Back to browsing" title="Back to browsing (Esc)"><ChevronDown aria-hidden="true" /></button>
        {nativeAudio && <ControlButton label="Output device" onClick={() => setOption("outputDevice")}>
          <MonitorSpeaker aria-hidden="true" />
        </ControlButton>}
        <ControlButton label="More options" onClick={openCommandPalette}><Ellipsis aria-hidden="true" /></ControlButton>
        <TitleBar inline />
      </div>
      {track ? (
        <div className="now-playing-stage">
          <div className="now-playing-console">
            <Cover src={track.artworkSrc} />
            <div className="now-playing-info">
              <div className="min-w-0 flex-1">
                <h1 id="now-playing-heading" className="truncate" title={track.title}>{track.title}</h1>
                <div className="now-playing-credit">
                  <EntityLink route={track.artistRoute} onNavigate={onClose}>{formatTrackArtists(track)}</EntityLink>
                  {track.explicit && <span title="Explicit" aria-label="Explicit">E</span>}
                  {track.source.kind === "catalog" && track.source.provider === "soundcloud" && (
                    <SoundcloudAttribution href={track.externalUrl} className="shrink-0" />
                  )}
                </div>
              </div>
              <LikeIndicator track={track} />
              <TrackQueueMenu title={track.title} open={menuOpen}
                localId={track.source.kind === "local" ? Number(track.id.slice(6)) : undefined}
                onOpen={() => setMenuOpen(true)} onClose={() => setMenuOpen(false)} getTrack={() => track}>
                <div className="flex items-center gap-2 text-sm text-fg-dim">
                  {track.albumTitle && <EntityLink route={track.albumRoute} onNavigate={onClose}>{track.albumTitle}</EntityLink>}
                  {track.year && <span>{track.year}</span>}
                  {format && <span>{format}</span>}
                  <ShareButton kind="track" id={track.id} title={track.title} sub={formatTrackArtists(track)} artworkUrl={track.artworkSrc} />
                </div>
              </TrackQueueMenu>
            </div>
            <ProgressBar disabled={false} />
            <TransportButtons disabled={false} />
            <div className="now-playing-utilities">
              <ControlButton label={tab === "lyrics" ? "Show queue" : "Show lyrics"}
                onClick={() => setTab(tab === "lyrics" ? "queue" : "lyrics")}>
                <Captions aria-hidden="true" />
              </ControlButton>
              <VolumeControl expandable />
              <ControlButton label="Equalizer" disabled={!nativeAudio} onClick={() => setOption("equalizer")}>
                <SlidersVertical aria-hidden="true" />
              </ControlButton>
            </div>
            {error && <p className="now-playing-error" role="alert">{error}</p>}
          </div>
          <QueueTabs tab={tab} onChange={setTab} onNavigate={onClose} />
        </div>
      ) : (
        <div className="now-playing-empty">
          <span><Music2 size={26} aria-hidden="true" /></span>
          <h1 id="now-playing-heading">Nothing playing</h1>
          <p>Play a track to see it here.</p>
        </div>
      )}
      {option && <AudioOptions option={option} onClose={() => setOption(null)} />}
    </section>
  );
}
