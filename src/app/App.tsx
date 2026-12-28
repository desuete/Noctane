import { useCallback, useEffect, useLayoutEffect, useState } from "react";
import { BootView } from "@/views/BootView";
import { ImportDialog } from "@/components/import/ImportDialog";
import { CommandPalette } from "@/components/layout/CommandPalette";
import { NowPlayingView } from "@/views/NowPlayingView";
import { QueueDrawer } from "@/components/queue/QueueDrawer";
import { PlayerBar } from "@/components/layout/PlayerBar";
import { Sidebar } from "@/components/layout/Sidebar";
import { TopBar } from "@/components/layout/TopBar";
import { ToastViewport } from "@/components/ui/ToastViewport";
import { ArtworkWorkspace } from "@/components/ui/ArtworkWorkspace";
import { CanvasBg } from "@/components/ui/CanvasBg";
import { startDiscordPresenceSync } from "@/services/discordPresence";
import { useLibraryStore } from "@/store/libraryStore";
import { useCatalogStore } from "@/store/catalogStore";
import { useAuthStore } from "@/store/authStore";
import { useTasteStore } from "@/store/tasteStore";
import { TasteEditor } from "@/components/settings/MusicTaste";
import { currentTrack, usePlayerStore, useProgressStore } from "@/store/playerStore";
import { listen } from "@tauri-apps/api/event";
import { isTauri } from "@tauri-apps/api/core";
import { useListeningHistoryStore } from "@/store/listeningHistoryStore";
import { settingsApi } from "@/services/settingsApi";
import { toast } from "@/services/toast";
import { errorMessage } from "@/services/libraryApi";
import { startInterfaceSounds } from "@/services/interfaceSounds";
import { PerformanceOverlay } from "@/components/settings/PerformanceOverlay";
import { Router } from "./Router";
import { perfLogEvent } from "@/services/perfApi";
import { navigate, useRoute } from "@/store/navigationStore";
import { selectionAccent, useSettingsStore } from "@/store/settingsStore";

export function App() {
  const [bootComplete, setBootComplete] = useState(false);
  const finishBoot = useCallback(() => setBootComplete(true), []);
  const [nowPlayingOpen, setNowPlayingOpen] = useState(false);
  const closeNowPlaying = useCallback(() => setNowPlayingOpen(false), []);
  const initialize = useAuthStore((s) => s.initialize);
  const owner = useAuthStore((s) => !s.initialized ? "" : s.user ? "account:" + s.user.userId : "device");
  const onboarding = useTasteStore((s) => s.owner === owner && s.status === "onboarding");
  useEffect(() => {
    if (owner) void useTasteStore.getState().open(owner);
  }, [owner]);
  const discordPendingUntil = useAuthStore((s) => s.discordPendingUntil);
  const route = useRoute();
  const openNowPlaying = useCallback(() => setNowPlayingOpen(true), []);
  const [drawer, setDrawer] = useState<"queue" | "lyrics" | null>(null);
  const recent = useListeningHistoryStore((state) => state.tracks);

  function toggleQueue() {
    perfLogEvent(crypto.randomUUID(), null, "queue.button_clicked", null);
    setDrawer("queue");
  }
  const playerPanels = {
    onToggleQueue: toggleQueue,
    queueOpen: drawer === "queue",
    onLyrics: () => setDrawer("lyrics"),
    lyricsOpen: drawer === "lyrics",
  };

  useEffect(() => {
    let lastTrack: string | null = null;
    let notificationFailed = false;
    let historyWriteFailed = false;
    function saveHistory(write: () => void) {
      try {
        write();
        historyWriteFailed = false;
      } catch (error) {
        if (!historyWriteFailed) toast(`Could not save listening history: ${errorMessage(error)}`, "error");
        historyWriteFailed = true;
      }
    }
    // Some catalog items only get a duration when the engine opens the stream.
    const stopProgress = useProgressStore.subscribe(({ durationMs }, previous) => {
      if (!durationMs || durationMs === previous.durationMs || useSettingsStore.getState().privateSession) return;
      const { tracks } = useListeningHistoryStore.getState();
      const player = usePlayerStore.getState();
      if (player.status !== "playing" || !tracks[0] || tracks[0].durationMs || tracks[0].id !== currentTrack(player)?.id) return;
      saveHistory(() => useListeningHistoryStore.setState({ tracks: [{ ...tracks[0], durationMs }, ...tracks.slice(1)] }));
    });
    const stopPlayer = usePlayerStore.subscribe((state) => {
      if (state.status !== "playing") {
        if (state.status === "idle") lastTrack = null;
        return;
      }
      const track = currentTrack(state);
      if (!track || track.id === lastTrack) return;
      lastTrack = track.id;
      const preferences = useSettingsStore.getState();
      if (!preferences.privateSession) {
        const durationMs = track.durationMs || useProgressStore.getState().durationMs;
        saveHistory(() => useListeningHistoryStore.getState().record({ ...track, durationMs }));
      }
      if (preferences.trackNotifications) {
        void settingsApi.notifyTrack(track.title, track.artistName ?? "", preferences.muteFullscreenNotifications)
          .then(() => { notificationFailed = false; })
          .catch((error) => {
            if (notificationFailed) return;
            notificationFailed = true;
            toast(`Track notifications are unavailable: ${errorMessage(error)}`, "error");
          });
      }
    });
    return () => { stopPlayer(); stopProgress(); };
  }, []);

  useEffect(() => useLibraryStore.subscribe((state, previous) => {
    const { playlistNotifications, muteFullscreenNotifications } = useSettingsStore.getState();
    if (!playlistNotifications || previous.revision === 0 || state.revision === previous.revision) return;
    const updated = state.playlists.find((playlist) => {
      const old = previous.playlists.find(({ id }) => id === playlist.id);
      return !old || playlist.updatedAt !== old.updatedAt || playlist.trackCount !== old.trackCount || playlist.name !== old.name;
    });
    const removed = previous.playlists.find(({ id }) => !state.playlists.some((playlist) => playlist.id === id));
    if (updated || removed) {
      void settingsApi.notifyTrack(updated ? "Playlist updated" : "Playlist removed", updated?.name ?? removed?.name ?? "", muteFullscreenNotifications)
        .catch((error) => toast(`Playlist notification failed: ${errorMessage(error)}`, "error"));
    }
  }), []);

  useEffect(startInterfaceSounds, []);

  useEffect(() => {
    const transport = (action: "toggle" | "previous" | "next") => {
      const player = usePlayerStore.getState();
      if (action === "toggle") player.toggle();
      if (action === "previous") player.previous();
      if (action === "next") player.next();
    };
    const shortcuts = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.repeat || event.altKey || !(event.target instanceof Element) ||
          event.target.closest("input, textarea, select, [contenteditable], [role=dialog], button") ||
          document.querySelector("dialog[open], [role=dialog][aria-modal=true]")) return;
      if (event.ctrlKey && event.code === "ArrowRight") transport("next");
      else if (event.ctrlKey && event.code === "ArrowLeft") transport("previous");
      else if (!event.ctrlKey && !event.metaKey && event.code === "Space") transport("toggle");
      else return;
      event.preventDefault();
    };
    window.addEventListener("keydown", shortcuts);
    const unlisten = isTauri() ? listen<"toggle" | "previous" | "next">("settings://media-action", ({ payload }) => transport(payload))
      .catch((error) => {
        toast(`Could not listen for desktop shortcuts: ${errorMessage(error)}`, "error");
      }) : undefined;
    return () => {
      window.removeEventListener("keydown", shortcuts);
      void unlisten?.then((off) => off?.());
    };
  }, []);

  useLayoutEffect(() => {
    const root = document.documentElement;
    const scheme = window.matchMedia("(prefers-color-scheme: light)");
    const apply = ({ theme, accent, density, glassBlur, glassOpacity, ambientGlow, reduceMotion }: ReturnType<typeof useSettingsStore.getState>) => {
      root.dataset.theme = theme === "system" ? (scheme.matches ? "light" : "dark") : theme;
      root.dataset.density = density;
      root.toggleAttribute("data-reduce-motion", reduceMotion);
      root.toggleAttribute("data-ambient-glow", ambientGlow);
      root.style.setProperty("--user-accent", selectionAccent(accent).color);
      root.style.setProperty("--glass-blur", `${glassBlur}px`);
      root.style.setProperty("--glass-opacity", `${glassOpacity}%`);
    };
    const sync = () => apply(useSettingsStore.getState());
    sync();
    scheme.addEventListener("change", sync);
    const unsubscribe = useSettingsStore.subscribe((settings, previous) => {
      if (settings.theme !== previous.theme || settings.accent !== previous.accent ||
        settings.density !== previous.density || settings.glassBlur !== previous.glassBlur ||
        settings.glassOpacity !== previous.glassOpacity || settings.ambientGlow !== previous.ambientGlow ||
        settings.reduceMotion !== previous.reduceMotion) apply(settings);
    });
    return () => {
      scheme.removeEventListener("change", sync);
      unsubscribe();
    };
  }, []);

  useEffect(() => {
    void initialize();
  }, [initialize]);

  useEffect(() => {
    const retry = () => {
      const { session_status, refreshStatus } = useAuthStore.getState();
      if (session_status === "stored_session_offline" || session_status === "restore_failed") {
        void refreshStatus();
      }
    };
    window.addEventListener("online", retry);
    window.addEventListener("focus", retry);
    return () => {
      window.removeEventListener("online", retry);
      window.removeEventListener("focus", retry);
    };
  }, []);

  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    const sync = () => {
      if (active) void useAuthStore.getState().syncAuthCallbacks();
    };
    const listener = listen("supabase-auth-result", sync);
    void listener.then(sync, () => {});
    return () => {
      active = false;
      void listener.then((unlisten) => unlisten(), () => {});
    };
  }, []);

  useEffect(() => {
    if (!discordPendingUntil) return;
    const timer = setTimeout(
      () => void useAuthStore.getState().syncAuthCallbacks(),
      Math.max(0, discordPendingUntil * 1000 - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [discordPendingUntil]);

  useEffect(() => {
    // Resolve and attach MPV (or the HTML fallback) while the boot screen is visible,
    // rather than adding the engine-selection IPC round trip to the first Play click.
    usePlayerStore.getState().prepareEngine();
    void usePlayerStore.getState().restoreAutoplay();
    const catalog = useCatalogStore.getState();
    if (catalog.status === "idle") void catalog.loadHome();
    void useLibraryStore.getState().refresh();
    perfLogEvent(crypto.randomUUID(), null, "app.mounted", null);
    return startDiscordPresenceSync();
  }, []);

  if (!bootComplete) {
    return <BootView onComplete={finishBoot} />;
  }

  return (
    <div className="app-frame relative isolate flex h-full flex-col bg-app text-fg"
      data-now-playing={nowPlayingOpen || undefined}>
      <div className="app-shell">
        <a className="app-skip-link" href="#app-main" onClick={(event) => {
          event.preventDefault();
          document.getElementById("app-main")?.focus({ preventScroll: true });
        }}>Skip to content</a>
        <Sidebar onNavigate={closeNowPlaying} />
        <ArtworkWorkspace>
          {route.page !== "home" && <CanvasBg paused={nowPlayingOpen} />}
          {!nowPlayingOpen && <TopBar />}
          <main id="app-main" className="app-page-content" tabIndex={-1}>
            <div key={route.page} className="app-route" data-page={route.page} hidden={nowPlayingOpen}><Router recent={recent} /></div>
            {nowPlayingOpen && <NowPlayingView onClose={closeNowPlaying} />}
          </main>
        </ArtworkWorkspace>
        {!nowPlayingOpen && <PlayerBar onOpenNowPlaying={openNowPlaying} {...playerPanels} />}
        {drawer && <QueueDrawer initialTab={drawer} onClose={() => setDrawer(null)} onNavigate={closeNowPlaying} />}
        {onboarding && <TasteEditor key={owner} onboarding onClose={() => {
          closeNowPlaying();
          setDrawer(null);
          navigate({ page: "home" });
        }} />}
      </div>
      <CommandPalette onOpenNowPlaying={openNowPlaying} onNavigate={closeNowPlaying} />
      <ImportDialog />
      <PerformanceOverlay />
      <ToastViewport />
    </div>
  );
}
