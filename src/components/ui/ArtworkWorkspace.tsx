import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import { currentTrack, usePlayerStore } from "@/store/playerStore";
import { useSettingsStore } from "@/store/settingsStore";
import { artworkGlow } from "@/utils/artworkGlow";

const PageArtwork = createContext<((src: string | null) => void) | null>(null);

export function usePageArtwork(src?: string | null) {
  const setArtwork = useContext(PageArtwork);
  useEffect(() => {
    if (!src || !setArtwork) return;
    setArtwork(src);
    return () => setArtwork(null);
  }, [src, setArtwork]);
}

export function ArtworkWorkspace({ children }: { children: ReactNode }) {
  const glow = useRef<HTMLDivElement>(null);
  const [pageArtwork, setPageArtwork] = useState<string | null>(null);
  const enabled = useSettingsStore((s) => s.ambientGlow && s.backgroundMode !== "plain" && s.theme !== "light");
  const src = usePlayerStore((s) => enabled ? pageArtwork ?? currentTrack(s)?.artworkSrc : null);

  useEffect(() => {
    let cancelled = false;
    // Keep the previous colors through quick skips and while the next cover decodes.
    const timer = window.setTimeout(async () => {
      const palette = src ? await artworkGlow(src) : null;
      if (cancelled || !glow.current) return;
      glow.current.style.setProperty("--glow-core", palette?.core ?? null);
      glow.current.style.setProperty("--glow-edge", palette?.edge ?? null);
    }, 100);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [src]);

  return (
    <div className="app-workspace">
      <div className="workspace-glow" ref={glow} aria-hidden="true" />
      <PageArtwork.Provider value={setPageArtwork}>{children}</PageArtwork.Provider>
    </div>
  );
}
