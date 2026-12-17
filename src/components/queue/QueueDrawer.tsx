import { useEffect, useId, useState, type KeyboardEvent } from "react";
import { X, ListMusic, Mic2 } from "lucide-react";
import { ControlButton } from "@/components/player/TransportControls";
import { LyricsPanel } from "@/components/ui/LyricsPanel";
import { Modal } from "@/components/ui/Modal";
import { usePlayerStore } from "@/store/playerStore";
import { perfLogEvent } from "@/services/perfApi";
import { QueuePanel } from "./QueuePanel";

export function QueueDrawer({ initialTab = "queue", onClose, onNavigate }: { initialTab?: "queue" | "lyrics"; onClose: () => void; onNavigate?: () => void }) {
  const [tab, setTab] = useState(initialTab);
  const count = usePlayerStore((s) => Math.max(0, s.queue.length - Math.max(0, s.index)));
  const id = useId();

  useEffect(() => {
    perfLogEvent(crypto.randomUUID(), null, "queue.panel_visibility", "open");
    return () => perfLogEvent(crypto.randomUUID(), null, "queue.panel_visibility", "close");
  }, []);

  function switchTab(event: KeyboardEvent<HTMLDivElement>) {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const next = event.key === "Home" ? "queue" : event.key === "End" ? "lyrics" : tab === "queue" ? "lyrics" : "queue";
    setTab(next);
    document.getElementById(`${id}-${next}`)?.focus();
  }

  function content(dismiss: () => void, navigate: () => void) {
    return (
      <div className="queue-drawer-inner">
        <header className="queue-drawer-header">
          <div className="queue-tabs" role="tablist" aria-label="Queue and lyrics" onKeyDown={switchTab}>
            <button type="button" role="tab" data-initial-focus={initialTab === "queue" || undefined} id={`${id}-queue`} aria-controls={`${id}-panel`}
              aria-selected={tab === "queue"} tabIndex={tab === "queue" ? 0 : -1} onClick={() => setTab("queue")}>
              <ListMusic size={21} aria-hidden="true" /> Queue ({count})
            </button>
            <button type="button" role="tab" data-initial-focus={initialTab === "lyrics" || undefined} id={`${id}-lyrics`} aria-controls={`${id}-panel`}
              aria-selected={tab === "lyrics"} tabIndex={tab === "lyrics" ? 0 : -1} onClick={() => setTab("lyrics")}>
              <Mic2 size={19} aria-hidden="true" /> Lyrics
            </button>
          </div>
          <ControlButton label={tab === "queue" ? "Close queue" : "Close lyrics"} onClick={dismiss}><X size={18} aria-hidden="true" /></ControlButton>
        </header>
        <div key={tab} className="queue-tab-content" id={`${id}-panel`} role="tabpanel" aria-labelledby={`${id}-${tab}`} tabIndex={0}>
          {tab === "queue" ? <QueuePanel onNavigate={navigate} showTransport /> : <LyricsPanel />}
        </div>
      </div>
    );
  }

  return (
    <Modal label={tab === "queue" ? "Queue" : "Lyrics"} className="queue-drawer" onClose={onClose} jumpThrough>
      {(dismiss, closeNow) => content(dismiss, () => { closeNow(); onNavigate?.(); })}
    </Modal>
  );
}
