import { Pause, Play, Repeat, Repeat1, Shuffle, SkipBack, SkipForward, Volume2, VolumeX } from "lucide-react";
import { useEffect, useRef, useState, type CSSProperties, type MouseEventHandler, type ReactNode } from "react";
import { usePlayerStore, useProgressStore } from "@/store/playerStore";
import { formatDuration } from "@/utils/format";

export function ControlButton({
  label,
  onClick,
  active,
  disabled,
  expanded,
  children,
}: {
  label: string;
  onClick: MouseEventHandler<HTMLButtonElement>;
  active?: boolean;
  disabled?: boolean;
  expanded?: boolean;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      data-active={active || expanded || undefined}
      aria-pressed={active}
      aria-expanded={expanded}
      onClick={onClick}
      disabled={disabled}
      className="transport-control"
    >
      {children}
    </button>
  );
}

export function ProgressBar({ disabled }: { disabled: boolean }) {
  const position = useProgressStore((s) => s.positionMs);
  const duration = useProgressStore((s) => s.durationMs);
  const [preview, setPreview] = useState<number | null>(null);
  const seek = usePlayerStore.getState().seek;
  return (
    <div className="transport-timeline">
      <span className="text-right">{formatDuration(position)}</span>
      <div className="transport-seek" onPointerLeave={() => setPreview(null)}>
        {preview !== null && !disabled && duration > 0 && (
          <output aria-hidden="true" style={{ left: `${preview * 100}%` }}>{formatDuration(preview * duration)}</output>
        )}
      <input
        type="range"
        onPointerMove={(event) => {
          const rect = event.currentTarget.getBoundingClientRect();
          setPreview(Math.max(0, Math.min(1, (event.clientX - rect.left - 6) / (rect.width - 12))));
        }}
        aria-label="Seek"
        aria-valuetext={`${formatDuration(position)} of ${formatDuration(duration)}`}
        min={0}
        max={Math.max(duration, 1)}
        step={250}
        value={Math.min(position, duration)}
        disabled={disabled || duration <= 0}
        onChange={(e) => seek(Number(e.target.value))}
        className="transport-slider"
        style={{ "--meter": `${duration > 0 ? Math.min(position / duration, 1) * 100 : 0}%` } as CSSProperties}
      />
      </div>
      <span>{formatDuration(duration)}</span>
    </div>
  );
}

export function VolumeControl({ expandable = false }: { expandable?: boolean }) {
  const [touchOpen, setTouchOpen] = useState(false);
  const controls = useRef<HTMLDivElement>(null);
  const [touch, setTouch] = useState(() => expandable && !!window.matchMedia?.("(pointer: coarse)").matches);
  useEffect(() => {
    if (!touchOpen) return;
    const closeOutside = (event: PointerEvent) => {
      if (!controls.current?.contains(event.target as Node)) setTouchOpen(false);
    };
    document.addEventListener("pointerdown", closeOutside);
    return () => document.removeEventListener("pointerdown", closeOutside);
  }, [touchOpen]);
  const volume = usePlayerStore((s) => s.volume);
  const muted = usePlayerStore((s) => s.muted);
  const { setVolume, toggleMute } = usePlayerStore.getState();
  const Icon = muted || volume === 0 ? VolumeX : Volume2;
  return (
    <div className="transport-volume-controls" ref={controls} data-expanded={touchOpen || undefined}
      onPointerDownCapture={(event) => setTouch(expandable && event.pointerType === "touch")}
      onKeyDown={(event) => {
        if (event.key === "Escape" && touchOpen) {
          event.preventDefault();
          setTouchOpen(false);
        }
      }}>
      <ControlButton label={touch ? "Volume" : muted ? "Unmute" : "Mute"} expanded={touch ? touchOpen : undefined} onClick={() => {
        if (touch) setTouchOpen(open => !open);
        else toggleMute();
      }}>
        <Icon className="h-4 w-4" />
      </ControlButton>
      <input
        type="range"
        aria-label="Volume"
        aria-valuetext={`${muted ? 0 : Math.round(volume * 100)}%`}
        min={0}
        max={1}
        step={0.01}
        value={muted ? 0 : volume}
        onChange={(e) => setVolume(Number(e.target.value))}
        className="transport-slider transport-volume"
        style={{ "--meter": `${muted ? 0 : volume * 100}%` } as CSSProperties}
      />
    </div>
  );
}

export function TransportButtons({ disabled }: { disabled: boolean }) {
  const status = usePlayerStore((s) => s.status);
  const repeat = usePlayerStore((s) => s.repeat);
  const shuffle = usePlayerStore((s) => s.shuffle);
  const hasQueued = usePlayerStore((s) => s.queue.length > 0);
  const canStart = disabled && hasQueued;
  const hasNext = usePlayerStore((s) => s.index < s.queue.length - 1 || s.repeat === "all" || s.refillStatus === "loading");
  const { toggle, next, previous, cycleRepeat, toggleShuffle } = usePlayerStore.getState();
  const playing = status === "playing";
  const loading = status === "loading";
  const RepeatIcon = repeat === "one" ? Repeat1 : Repeat;

  return (
    <div className="transport-buttons" role="group" aria-label="Transport">
      <ControlButton label="Shuffle" onClick={toggleShuffle} active={shuffle} disabled={disabled}>
        <Shuffle size={17} aria-hidden="true" />
      </ControlButton>
      <ControlButton label="Previous" onClick={previous} disabled={disabled}>
        <SkipBack size={19} aria-hidden="true" />
      </ControlButton>
      <button
        type="button"
        title={loading ? "Pause while loading" : playing ? "Pause" : "Play"}
        aria-label={loading ? "Pause while loading" : playing ? "Pause" : "Play"}
        aria-busy={loading || undefined}
        onClick={canStart ? () => {
          const player = usePlayerStore.getState();
          player.playQueue(player.queue, 0);
        } : toggle}
        disabled={disabled && !canStart}
        className="transport-play"
      >
        {loading ? (
          <span className="size-4 animate-spin rounded-full border-2 border-current border-t-transparent" aria-hidden="true" />
        ) : playing ? (
          <Pause size={17} className="fill-current" aria-hidden="true" />
        ) : (
          <Play size={17} className="ml-0.5 fill-current" aria-hidden="true" />
        )}
      </button>
      <ControlButton label="Next" onClick={next} disabled={disabled || !hasNext}>
        <SkipForward size={19} aria-hidden="true" />
      </ControlButton>
      <ControlButton label={`Repeat: ${repeat}`} onClick={cycleRepeat} active={repeat !== "off"} disabled={disabled}>
        <RepeatIcon size={17} aria-hidden="true" />
      </ControlButton>
    </div>
  );
}
