import { useEffect } from "react";
import { Button } from "@/components/ui/Button";
import { NoctaneMark } from "@/components/ui/NoctaneMark";
import { useLibraryStore } from "@/store/libraryStore";
import { useCatalogStore } from "@/store/catalogStore";

function stage(status: string) {
  if (status === "idle") return 0;
  if (status === "loading") return 0.5;
  return 1;
}

export function BootView({ onComplete }: { onComplete: () => void }) {
  const library = useLibraryStore((s) => s.status);
  const catalog = useCatalogStore((s) => s.status);
  const progress = (stage(library) + stage(catalog)) / 2;
  const ready = progress === 1;
  const status = !ready ? "Loading your music…"
    : library === "error" ? "Couldn’t open your library."
    : catalog === "error" ? "Online music is unavailable." : "Ready";

  useEffect(() => {
    if (!ready) return;
    const timer = setTimeout(onComplete, 400);
    return () => clearTimeout(timer);
  }, [ready, onComplete]);

  return (
    <div className="fixed inset-0 z-50 flex flex-col items-center justify-center gap-5 bg-app text-fg">
      <div className="flex items-center gap-3 font-display text-display font-semibold tracking-tight">
        <NoctaneMark className="w-14 text-accent" />
        <span translate="no">Noctane</span>
      </div>
      <div className="h-1 w-56 overflow-hidden rounded-full bg-elevated" role="progressbar"
        aria-label="Loading music" aria-valuenow={progress * 100}>
        <div className="h-full bg-accent transition-transform origin-left" style={{ transform: `scaleX(${progress})` }} />
      </div>
      <span className="text-sm text-fg-dim" role="status">{status}</span>
      <div className="h-10">{ready && <Button onClick={onComplete}>Continue</Button>}</div>
    </div>
  );
}
