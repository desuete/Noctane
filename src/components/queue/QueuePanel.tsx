import { ArrowDown, ArrowUp, AudioLines, GripVertical, Pin, RefreshCw, Shuffle, X } from "lucide-react";
import { useMemo, useRef } from "react";
import { Artwork } from "@/components/ui/Artwork";
import { EntityLink } from "@/components/library/EntityLink";
import { Button } from "@/components/ui/Button";
import { ControlButton, TransportButtons } from "@/components/player/TransportControls";
import { formatTrackArtists } from "@/utils/trackArtists";
import { usePlayerStore } from "@/store/playerStore";
import { PROVIDER_NAMES } from "@/types/catalog";
import { formatDuration } from "@/utils/format";

export function QueuePanel({ onNavigate, showTransport }: { onNavigate: () => void; showTransport?: boolean }) {
  const queue = usePlayerStore((s) => s.queue);
  const index = usePlayerStore((s) => s.index);
  const autoplay = usePlayerStore((s) => s.autoplay);
  const context = usePlayerStore((s) => s.context);
  const original = usePlayerStore((s) => s.original);
  const recommendations = usePlayerStore((s) => s.recommendations);
  const refillStatus = usePlayerStore((s) => s.refillStatus);
  const repeat = usePlayerStore((s) => s.repeat);
  const firstSuggestion = useRef<HTMLButtonElement>(null);
  const selected = useMemo(() => new Set(original), [original]);
  const { setAutoplay, removeTrack, moveTrack, clearUpcoming, playQueue, addTracks, refreshRecommendations } = usePlayerStore.getState();
  const current = queue[index];
  const shuffle = usePlayerStore((s) => s.shuffle);
  const upcoming = queue.slice(index + 1);
  const occurrences = new Map<string, number>();

  const first = upcoming.findIndex((t) => recommendations.has(t));
  const suggested = upcoming.filter((t) => recommendations.has(t)).length;
  const source = current ? current.source.kind === "local" ? "Your library" : PROVIDER_NAMES[current.source.provider] : "—";
  const label = context?.kind === "album" ? "Album" : context?.kind === "artist" ? "Artist" : context?.kind === "track" ? "Selected track" : "Playlist";
  const message = repeat !== "off" ? "Smart Queue pauses during repeat."
    : refillStatus === "loading" ? "Finding similar tracks…"
    : refillStatus === "empty" ? "No more close matches found."
    : refillStatus === "error" ? "Couldn’t load recommendations."
    : refillStatus === "cleared" ? "Refresh to resume Smart Queue." : "";

  return (
    <div className="queue-panel">
      <div className="queue-actions">
        <p className="truncate">Playing from <strong>
          {context?.route ? <EntityLink route={context.route} onNavigate={onNavigate}>{context.title}</EntityLink>
            : context?.title ?? source}
        </strong></p>
        {first >= 0 && <Button variant="ghost" className="shrink-0 px-2 text-xs" onClick={() => firstSuggestion.current?.focus()}>
          {suggested} suggested
        </Button>}
        <ControlButton label="Shuffle queue" active={shuffle} disabled={!current} onClick={usePlayerStore.getState().toggleShuffle}>
          <Shuffle size={18} aria-hidden="true" />
        </ControlButton>
      </div>
      <div className="queue-content">
        {current && (
          <div className="queue-current" aria-current="true">
            <Artwork src={current.artworkSrc} kind="track" className="queue-cover" />
            <div className="queue-track-copy">
              <div className="queue-track-title" title={current.title}>{current.title}</div>
              <EntityLink route={current.artistRoute} onNavigate={onNavigate} className="queue-track-artist">
                {formatTrackArtists(current)}
              </EntityLink>
              {recommendations.has(current) && <span className="queue-origin truncate">Smart Queue · {recommendations.get(current)}</span>}
              {!selected.has(current) && !recommendations.has(current) && <span className="queue-origin">Added by you</span>}
            </div>
            <span className="queue-now"><AudioLines size={22} aria-hidden="true" /><span className="sr-only">Current track</span></span>
          </div>
        )}
        {upcoming.length > 0 ? (
          <ol className="queue-list" aria-label="Up next">
            {upcoming.map((track, i) => {
              const globalIndex = index + 1 + i;
              const reason = recommendations.get(track);
              const origin = reason ? "Suggested · " + reason : selected.has(track) ? label : "Added by you";
              const occurrence = occurrences.get(track.id) ?? 0;
              occurrences.set(track.id, occurrence + 1);
              return (
                <li
                  key={`${track.id}:${occurrence}`}
                  className="queue-row"
                  onAnimationEnd={(event) => event.currentTarget.classList.remove("queue-moved")}
                  draggable
                  onDragStart={(event) => {
                    event.dataTransfer.setData("application/x-noctane-track-index", String(globalIndex));
                    event.dataTransfer.effectAllowed = "move";
                  }}
                  onDragOver={(event) => { event.preventDefault(); event.dataTransfer.dropEffect = "move"; }}
                  onDrop={(event) => {
                    event.preventDefault();
                    const from = event.dataTransfer.getData("application/x-noctane-track-index");
                    if (from && Number(from) > index && Number(from) !== globalIndex) moveTrack(Number(from), globalIndex);
                  }}
                >
                  <GripVertical className="queue-grip" size={17} aria-hidden="true" />
                  <button type="button" className="queue-track-button" ref={i === first ? firstSuggestion : undefined}
                    aria-label={`Play ${track.title}`} aria-description={origin} title={track.title + " · " + origin} onClick={() => playQueue(queue, globalIndex)}>
                    <Artwork src={track.artworkSrc} kind="track" className="queue-cover" />
                    <span className="queue-track-copy">
                      <span className="queue-track-title">{track.title}</span>
                      <span className="queue-track-artist">{formatTrackArtists(track)}</span>
                      <span className="queue-origin truncate" data-selected={selected.has(track) || undefined}>{origin}</span>
                    </span>
                    {track.durationMs > 0 && <span className="queue-track-time">{formatDuration(track.durationMs)}</span>}
                  </button>
                  <div className="queue-row-actions">
                    {reason && <ControlButton label={`Keep ${track.title} in queue`} onClick={() => addTracks([track])}>
                      <Pin size={14} aria-hidden="true" />
                    </ControlButton>}
                    <ControlButton label={`Move ${track.title} up`} disabled={i === 0} onClick={() => moveTrack(globalIndex, globalIndex - 1)}><ArrowUp size={14} aria-hidden="true" /></ControlButton>
                    <ControlButton label={`Move ${track.title} down`} disabled={i === upcoming.length - 1 || i + 1 === first} onClick={() => moveTrack(globalIndex, globalIndex + 1)}><ArrowDown size={14} aria-hidden="true" /></ControlButton>
                    <ControlButton label={`Remove ${track.title}`} onClick={(event) => {
                      const row = event.currentTarget.closest(".queue-row");
                      row?.nextElementSibling?.classList.add("queue-moved");
                      removeTrack(globalIndex);
                    }}><X size={15} aria-hidden="true" /></ControlButton>
                  </div>
                </li>
              );
            })}
          </ol>
        ) : !current || !autoplay || !message ? (
          <p className="queue-empty">{current ? "No upcoming tracks." : "Play a track to start the queue."}</p>
        ) : null}
        {current && autoplay && message && <p role="status" className="queue-empty">{message}</p>}
      </div>
      <footer className="queue-footer">
        <Button variant="ghost" onClick={() => setAutoplay(!autoplay)} aria-pressed={autoplay}>
          Smart Queue {autoplay ? "on" : "off"}
        </Button>
        <ControlButton label="Refresh recommendations" disabled={!current || !autoplay || refillStatus === "loading" || repeat !== "off"}
          onClick={refreshRecommendations}>
          <RefreshCw size={16} aria-hidden="true" />
        </ControlButton>
        <Button variant="ghost" onClick={clearUpcoming} disabled={upcoming.length === 0}>Clear upcoming</Button>
      </footer>
      {showTransport && <div className="queue-transport"><TransportButtons disabled={!current} /></div>}
    </div>
  );
}
