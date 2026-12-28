import { useEffect, useMemo, useState } from "react";
import { useCatalogLikes } from "@/components/library/LikeIndicator";
import { discoverMusic, rankHome, tasteSignals, type Suggestion } from "@/playback/homeRecommendations";
import { recordingKeys } from "@/playback/recommendations";
import { catalogQueue, localQueue } from "@/playback/sources";
import { artistFor, artistKey, genres } from "@/playback/taste";
import type { PlayerTrack } from "@/playback/types";
import { useLibraryStore } from "@/store/libraryStore";
import { useTasteStore } from "@/store/tasteStore";
import { useSettingsStore } from "@/store/settingsStore";
import type { CatalogTrack } from "@/types/catalog";

export function useHomePicks(catalog: CatalogTrack[], disabled: boolean, retry: number) {
  const library = useLibraryStore((s) => s.tracks);
  const ready = useLibraryStore((s) => s.status === "ready");
  const revision = useTasteStore((s) => s.revision);
  const status = useTasteStore((s) => s.status);
  // Snapshot on arrival and explicit edits. Playing or liking a song must not move cards under the pointer.
  const signals = useMemo(() => {
    const likes = [...useCatalogLikes.getState().tracks, ...localQueue(useLibraryStore.getState().likedTracks)];
    return tasteSignals(useTasteStore.getState().profile, status === "ready" ? likes : []);
  }, [revision, status, ready]);

  const [results, setResults] = useState<{ signals: typeof signals; tracks: Suggestion[] }>();
  const fetch = signals.personal && !disabled && status === "ready";
  useEffect(() => {
    if (!fetch) return;
    const controller = new AbortController();
    void discoverMusic(signals, controller.signal).then((tracks) => {
      if (!controller.signal.aborted) setResults({ signals, tracks });
    }).catch(() => {
      if (!controller.signal.aborted) setResults({ signals, tracks: [] });
    });
    return () => controller.abort();
  }, [signals, fetch, retry]);

  const allowed = useMemo(() => (track: PlayerTrack) => {
    const { fewer, avoid } = signals.profile;
    const credit = artistFor(track);
    return (track.source.kind === "local" || !!credit.name) && !recordingKeys(track).some((key) => signals.blocked.has(key))
      && !fewer.includes(artistKey(credit.name)) && !genres(track.genre).some((g) => avoid.includes(g))
      && (signals.records.get(track.id)?.skips ?? 0) < 2;
  }, [signals]);
  const pool = useMemo(() => {
    const feed = disabled ? [] : catalogQueue(catalog);
    if (!signals.personal) return feed.filter(allowed);
    return [...feed, ...localQueue(library.filter((track) => signals.artists.has(artistKey(track.artistName))
      || genres(track.genre).some((g) => signals.styles.has(g))))];
  }, [signals, catalog, disabled, library, allowed]);
  const discovered = fetch && signals === results?.signals ? results.tracks : undefined;
  const ranked = useMemo(() => signals.personal ? rankHome(signals, pool, discovered ?? []) : [], [signals, pool, discovered]);

  useEffect(() => {
    if (!ranked.length || (fetch && !discovered)) return;
    const timer = setTimeout(() => {
      const { profile, save, revision: current } = useTasteStore.getState();
      if (current !== revision || useSettingsStore.getState().privateSession || document.hidden) return;
      const seen = [...new Set([...ranked.slice(0, 12).map((s) => s.track.id), ...profile.seen])].slice(0, 96);
      void save({ seen }, false);
    }, 2000);
    return () => clearTimeout(timer);
  }, [ranked, revision, fetch, discovered]);

  return { personal: signals.personal, allowed, ranked, waiting: fetch && !discovered,
    tracks: signals.personal ? ranked.map((item) => item.track) : pool };
}
