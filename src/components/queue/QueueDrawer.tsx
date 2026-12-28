import { useEffect, useId, useState, type KeyboardEvent } from "react";
import { List, ListMusic, Mic2, Quote, X } from "lucide-react";
import { ControlButton } from "@/components/player/TransportControls";
import { LyricsPanel } from "@/components/ui/LyricsPanel";
import { Modal } from "@/components/ui/Modal";
import { usePlayerStore } from "@/store/playerStore";
import { perfLogEvent } from "@/services/perfApi";
import { QueuePanel } from "./QueuePanel";

type Tab = "queue" | "lyrics";

export function QueueTabs({ tab, onChange, onNavigate, dismiss }: {
  tab: Tab;
  onChange: (tab: Tab) => void;
  onNavigate: () => void;
  dismiss?: () => void;
}) {
  const count = usePlayerStore((s) => Math.max(0, s.queue.length - Math.max(0, s.index)));
  const id = useId();
  const tabs: Tab[] = dismiss ? ["queue", "lyrics"] : ["lyrics", "queue"];

  function switchTab(event: KeyboardEvent<HTMLDivElement>) {
    if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const next = event.key === "Home" ? tabs[0] : event.key === "End" ? tabs[1] : tab === "queue" ? "lyrics" : "queue";
    onChange(next);
    document.getElementById(`${id}-${next}`)?.focus();
  }

  return (
    <div className="queue-drawer-inner">
      <header className="queue-drawer-header">
        <div className="queue-tabs" role="tablist" aria-label="Queue and lyrics" onKeyDown={switchTab}>
          {tabs.map((name) => {
            const Icon = name === "queue" ? (dismiss ? ListMusic : List) : (dismiss ? Mic2 : Quote);
            return <button key={name} type="button" role="tab" data-initial-focus={tab === name || undefined}
              id={`${id}-${name}`} aria-controls={`${id}-panel`} aria-selected={tab === name}
              tabIndex={tab === name ? 0 : -1} onClick={() => onChange(name)}>
              <Icon size={21} aria-hidden="true" />
              {name === "lyrics" ? "Lyrics" : dismiss ? `Queue (${count})` : "Queue"}
            </button>;
          })}
        </div>
        {dismiss && <ControlButton label={tab === "queue" ? "Close queue" : "Close lyrics"} onClick={dismiss}><X size={18} aria-hidden="true" /></ControlButton>}
      </header>
      <div key={tab} className="queue-tab-content" id={`${id}-panel`} role="tabpanel" aria-labelledby={`${id}-${tab}`} tabIndex={0}>
        {tab === "queue" ? <QueuePanel onNavigate={onNavigate} showTransport={!!dismiss} /> : <LyricsPanel embedded={!dismiss} />}
      </div>
    </div>
  );
}

export function QueueDrawer({ initialTab = "queue", onClose, onNavigate }: { initialTab?: Tab; onClose: () => void; onNavigate?: () => void }) {
  const [tab, setTab] = useState(initialTab);

  useEffect(() => {
    perfLogEvent(crypto.randomUUID(), null, "queue.panel_visibility", "open");
    return () => perfLogEvent(crypto.randomUUID(), null, "queue.panel_visibility", "close");
  }, []);

  return (
    <Modal label={tab === "queue" ? "Queue" : "Lyrics"} className="queue-drawer" onClose={onClose} jumpThrough>
      {(dismiss, closeNow) => <QueueTabs tab={tab} onChange={setTab} dismiss={dismiss}
        onNavigate={() => { closeNow(); onNavigate?.(); }} />}
    </Modal>
  );
}
