import { useEffect, useState } from "react";
import { usePlayerStore } from "@/store/playerStore";
import { useSettingsStore } from "@/store/settingsStore";

export function PerformanceOverlay() {
  const enabled = useSettingsStore((state) => state.performanceOverlay);
  const engine = usePlayerStore((state) => state.engine);
  const [fps, setFps] = useState<number | null>(null);
  useEffect(() => {
    if (!enabled) return;
    let frames = 0;
    let start = performance.now();
    let frameId: number;
    const frame = (now: number) => {
      frames += 1;
      if (now - start >= 1000) {
        setFps(Math.round(frames * 1000 / (now - start)));
        start = now;
        frames = 0;
      }
      frameId = requestAnimationFrame(frame);
    };
    frameId = requestAnimationFrame(frame);
    return () => cancelAnimationFrame(frameId);
  }, [enabled]);

  return enabled ? <output aria-label="Performance overlay" aria-live="off" className="pointer-events-none fixed bottom-28 right-4 z-50 rounded-lg border border-white/10 bg-elevated px-3 py-1 text-xs text-fg">
    {fps === null ? "Measuring frames" : `${fps} FPS`} · {engine ?? "Audio engine initializing"}
  </output> : null;
}
