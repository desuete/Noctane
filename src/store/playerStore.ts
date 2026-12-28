import { toast } from "@/services/toast";
import { create, createStore } from "zustand";
import { catalogApi } from "@/services/catalogApi";
import { errorMessage } from "@/services/libraryApi";
import { perfLogEvent } from "@/services/perfApi";
import { useListeningHistoryStore } from "./listeningHistoryStore";
import { useTasteStore } from "./tasteStore";
import { learn } from "@/playback/taste";
import { useSettingsStore } from "./settingsStore";

// Frontend-side dedupe for YTM yt-dlp prefetch intent.
// Backend YtDlpCache remains the source of truth for cache/in-flight deduplication and execution.
// IPC contract preserved: catalog_prefetch_yt_dlp { videoId, requestId, source }.
// Completion accounting limitation (frontend-only): IPC success/failure settles frontend admission;
// it does NOT prove yt-dlp extraction/cache completion (backend resolves asynchronously). A reliable
// extraction-completion signal would require a backend event/command (future phase).

const YT_DLP_PREFETCH_DEDUPE_MS = 1500;

// Hover prefetch is debounced and globally bounded so pointer sweeps do not flood backend.
// Only pre-backend pending hover intents are dropped/cancelled; never in-flight/resolver work.
const HOVER_PREFETCH_DWELL_MS = 150;
const MAX_PENDING_HOVER_PREFETCH = 3; // keep most recently hovered pending intents
const pendingHoverPrefetch = new Map<string, ReturnType<typeof setTimeout>>();

// Proactive visibility warming (no hover). Bounded, deduped, and drop-only for not-yet-dispatched intents.
const VISIBLE_PREFETCH_SETTLE_MS = 120;
const MAX_VISIBLE_PREFETCH_TARGETS = 3;
const MAX_BACKGROUND_WARMING_DISPATCHED = 3; // hover + visible_window dispatched-but-IPC-unsettled (conservative, unchanged)
const MAX_BACKGROUND_PENDING = 24; // bounded progressive background scheduler queue (session-only)

// P1 queue-next Busy retry: bounded exponential backoff so the first upcoming track is not
// abandoned when both prefetch permits are temporarily occupied. yt-dlp extractions take
// seconds, so retries span a window long enough for a permit to be freed.
const P1_BUSY_MAX_RETRIES = 8;
const P1_BUSY_BASE_DELAY_MS = 500;
const P1_BUSY_MAX_DELAY_MS = 8000;

// Queue refill retry: bounded exponential backoff for recommendation failures.
// Keeps autoplay alive when provider/network is temporarily unavailable.
const REFILL_MAX_RETRIES = 5;
const REFILL_BASE_DELAY_MS = 1000;
const REFILL_MAX_DELAY_MS = 30000;

let visiblePrefetchTimer: ReturnType<typeof setTimeout> | null = null;
let desiredVisiblePrefetch: string[] = [];

let refillRetries = 0;
let refillTimer: ReturnType<typeof setTimeout> | null = null;
let refill: { controller: AbortController; promise: Promise<void> } | null = null;

function cancelRefill() {
  refill?.controller.abort();
  refill = null;
  if (refillTimer) clearTimeout(refillTimer);
  refillTimer = null;
  refillRetries = 0;
}

export function __resetRefillStateForTesting() {
  cancelRefill();
  listening = null;
  usePlayerStore.setState(usePlayerStore.getInitialState());
}

// Global scheduler priority (lower number = higher priority). P2/P3/P4 represented for future discovery.
type SchedulerPriority = 0 | 1 | 2 | 3 | 4; // P0 play, P1 queue-next, P2 visible/open page, P3 remaining home, P4 other
type SchedulerState = "pending" | "dispatched" | "dropped";

interface SchedulerItem {
  videoId: string;
  priority: SchedulerPriority;
  source: string;
  enqueueTs: number;
  lastSeenTs: number;
  state: SchedulerState;
  attempts: number;
  requestId: string | null;
  ipcSettled: boolean;
  visibleDesired: boolean; // for obsolete visible-only pending drops
  // P1 Busy retry state
  retryTimer: ReturnType<typeof setTimeout> | null;
  busyRetries: number;
}

const schedulerItems = new Map<string, SchedulerItem>();
const pendingBackground: string[] = []; // bounded, ordered by enqueue; tie-break uses enqueueTs
const dispatchedBackground = new Set<string>(); // hover/visible_window dispatched, IPC-unsettled (bounded)

// Recent intent memory for 1500ms dedupe semantics (high can override recent background).
const recentYtDlpPrefetch = new Map<string, { at: number; priority: "high" | "background"; schedulerPriority: SchedulerPriority }>();

// Remove expired entries (older than dedupe window) to prevent unbounded growth.
function cleanupRecentPrefetch(now: number) {
  for (const [videoId, entry] of recentYtDlpPrefetch) {
    if (now - entry.at >= YT_DLP_PREFETCH_DEDUPE_MS) {
      recentYtDlpPrefetch.delete(videoId);
    }
  }
}

function logPrefetch(event: string, details: string) {
  perfLogEvent(crypto.randomUUID(), "youtubemusic", event, details);
}

function isBackgroundSchedulerPriority(p: SchedulerPriority): boolean {
  return p >= 2;
}

function isTrackIntent(source: string): boolean {
  return source === "hover" || source === "focus";
}

function priorityFromRequest(source: string, priority: "high" | "background"): SchedulerPriority {
  if (priority === "high" || source === "high_priority_play") return 0;
  if (source === "queue_next") return 1;
  if (source === "visible_window" || isTrackIntent(source)) return 2;
  if (source === "home_remaining") return 3;
  if (source === "catalog_discovered") return 4;
  return 4;
}

function schedulerCounts() {
  return {
    pending: pendingBackground.length,
    active_background: dispatchedBackground.size,
  };
}

function logScheduler(event: string, details: string) {
  logPrefetch(event, details);
}

function shouldDedupeIntent(
  videoId: string,
  priority: "high" | "background",
  source: string,
  schedulerPriority: SchedulerPriority,
): boolean {
  const now = Date.now();
  cleanupRecentPrefetch(now);
  const existing = recentYtDlpPrefetch.get(videoId);
  if (existing && now - existing.at < YT_DLP_PREFETCH_DEDUPE_MS) {
    // Let an in-flight hover inherit queue-next retries without dispatching a second request.
    if (schedulerPriority === 1 && existing.schedulerPriority > 1 && schedulerItems.has(videoId)) return false;
    // Explicit Play/high-priority must not be suppressed by recent background.
    if (!(priority === "high" && existing.priority === "background")) {
      perfLogEvent(
        crypto.randomUUID(),
        "youtubemusic",
        "ytm.prefetch_intent_deduped",
        `video_id=${videoId} priority=${priority} source=${source} previous_priority=${existing.priority} scheduler_priority=P${schedulerPriority}`,
      );
      return true;
    }
  }
  return false;
}

function rememberIntent(videoId: string, priority: "high" | "background", schedulerPriority: SchedulerPriority) {
  const now = Date.now();
  cleanupRecentPrefetch(now);
  const intent = { at: now, priority, schedulerPriority };
  recentYtDlpPrefetch.set(videoId, intent);
  return intent;
}

function makeRequestId(): string {
  return typeof crypto !== "undefined" && "randomUUID" in crypto ? crypto.randomUUID() : `${Date.now()}-${Math.random()}`;
}

function removeFromPendingBackground(videoId: string) {
  const idx = pendingBackground.indexOf(videoId);
  if (idx >= 0) pendingBackground.splice(idx, 1);
}

function removeWorkItem(videoId: string) {
  const item = schedulerItems.get(videoId);
  if (item) clearRetryTimer(item);
  removeFromPendingBackground(videoId);
  schedulerItems.delete(videoId);
}

function clearRetryTimer(item: SchedulerItem) {
  if (item.retryTimer) {
    clearTimeout(item.retryTimer);
    item.retryTimer = null;
  }
}

function dispatchItem(item: SchedulerItem, trackBackground: boolean) {
  // Clear any stale retry timer so a retry timer from a previous Busy response
  // cannot cause duplicate dispatches for the same item.
  clearRetryTimer(item);

  const requestId = item.requestId ?? makeRequestId();
  item.requestId = requestId;
  item.state = "dispatched";
  item.ipcSettled = false;
  item.attempts += 1;
  if (trackBackground) dispatchedBackground.add(item.videoId);

  const priorityLabel = item.priority === 0 ? "high" : "background";
  const intent = rememberIntent(item.videoId, priorityLabel, item.priority);
  const counts = schedulerCounts();
  perfLogEvent(
    requestId,
    "youtubemusic",
    "ytm.prefetch_intent",
    `video_id=${item.videoId} request_id=${requestId} source=${item.source} priority=${priorityLabel} admitted=1 scheduler_priority=P${item.priority}`,
  );
  perfLogEvent(
    requestId,
    "youtubemusic",
    "ytm.prefetch_ipc_dispatch",
    `video_id=${item.videoId} request_id=${requestId} source=${item.source}`,
  );
  logScheduler(
    "ytm.scheduler_item_dispatched",
    `video_id=${item.videoId} request_id=${requestId} source=${item.source} priority=P${item.priority} pending=${counts.pending} active_background=${counts.active_background}`,
  );

  let retryScheduled = false;
  void catalogApi
    .prefetchYtDlp(item.videoId, requestId, item.source)
    .then((disposition) => {
      perfLogEvent(
        requestId,
        "youtubemusic",
        "ytm.prefetch_ipc_success",
        `video_id=${item.videoId} request_id=${requestId} source=${item.source} disposition=${disposition ?? "unknown"}`,
      );
      // Queue-next work is useful only if it actually gets admitted. Retry with bounded
      // exponential backoff so the first upcoming track is not abandoned when both prefetch
      // permits are temporarily occupied. Explicit Play (P0) is never retried here and never
      // waits on background prefetch capacity.
      if (disposition === "busy" && item.priority === 1 && item.busyRetries < P1_BUSY_MAX_RETRIES
        && schedulerItems.get(item.videoId) === item) {
        retryScheduled = true;
        item.busyRetries++;
        item.state = "pending";
        item.ipcSettled = true;
        const delay = Math.min(
          P1_BUSY_BASE_DELAY_MS * Math.pow(2, item.busyRetries - 1),
          P1_BUSY_MAX_DELAY_MS,
        );
        item.retryTimer = setTimeout(() => dispatchItem(item, false), delay);
        perfLogEvent(
          requestId,
          "youtubemusic",
          "ytm.prefetch_retry_scheduled",
          `video_id=${item.videoId} request_id=${requestId} source=${item.source} busy_retries=${item.busyRetries} delay_ms=${delay}`,
        );
      }
      if (disposition === "busy" && !retryScheduled && recentYtDlpPrefetch.get(item.videoId) === intent) {
        // A rejected visibility probe must not suppress a later hover or focus.
        recentYtDlpPrefetch.delete(item.videoId);
      }
    })
    .catch(() => {
      perfLogEvent(
        requestId,
        "youtubemusic",
        "ytm.prefetch_ipc_failure",
        `video_id=${item.videoId} request_id=${requestId} source=${item.source}`,
      );
    })
    .finally(() => {
      item.ipcSettled = true;
      if (!retryScheduled && schedulerItems.get(item.videoId) === item) schedulerItems.delete(item.videoId);
      if (trackBackground) {
        dispatchedBackground.delete(item.videoId);
        drainBackgroundScheduler();
      }
    });
}

function pickNextPendingBackground(): string | null {
  if (pendingBackground.length === 0) return null;
  let bestIdx = -1;
  let best: SchedulerItem | null = null;
  for (let i = 0; i < pendingBackground.length; i++) {
    const item = schedulerItems.get(pendingBackground[i]);
    if (!item || item.state !== "pending") continue;
    if (!best || item.priority < best.priority || (item.priority === best.priority &&
      (isTrackIntent(item.source) !== isTrackIntent(best.source)
        ? isTrackIntent(item.source)
        : item.enqueueTs < best.enqueueTs))) {
      best = item;
      bestIdx = i;
    }
  }
  if (bestIdx < 0 || !best) return null;
  pendingBackground.splice(bestIdx, 1);
  return best.videoId;
}

function drainBackgroundScheduler() {
  // Progressive drain: bounded dispatched-but-IPC-unsettled background work.
  // Lower priorities progress when higher-priority pending work is absent (selection by priority+enqueue).
  while (dispatchedBackground.size < MAX_BACKGROUND_WARMING_DISPATCHED) {
    const nextId = pickNextPendingBackground();
    if (!nextId) return;
    const item = schedulerItems.get(nextId);
    if (!item || item.state !== "pending") continue;
    dispatchItem(item, true);
  }
  const counts = schedulerCounts();
  logScheduler(
    "ytm.scheduler_queue_state",
    `pending=${counts.pending} active_background=${counts.active_background} reason=budget_full_or_idle`,
  );
}

function enqueueBackgroundItem(
  videoId: string,
  schedulerPriority: SchedulerPriority,
  source: string,
): void {
  const now = Date.now();
  const existing = schedulerItems.get(videoId);
  if (existing) {
    existing.lastSeenTs = now;
    if (schedulerPriority < existing.priority) {
      const prev = existing.priority;
      existing.priority = schedulerPriority;
      logScheduler(
        "ytm.scheduler_item_promoted",
        `video_id=${videoId} from=P${prev} to=P${schedulerPriority} source=${source}`,
      );
    }
    if (schedulerPriority <= existing.priority && (isTrackIntent(source) || !isTrackIntent(existing.source))) {
      existing.source = source;
    }
    if (source === "visible_window") existing.visibleDesired = true;
    // If already pending in background queue, keep single item (promotion may improve dispatch order).
    if (existing.state === "pending" && !pendingBackground.includes(videoId) && isBackgroundSchedulerPriority(existing.priority)) {
      if (pendingBackground.length < MAX_BACKGROUND_PENDING) pendingBackground.push(videoId);
    }
    logScheduler(
      "ytm.scheduler_item_deduped",
      `video_id=${videoId} source=${source} priority=P${existing.priority} state=${existing.state}`,
    );
    drainBackgroundScheduler();
    return;
  }

  if (pendingBackground.length >= MAX_BACKGROUND_PENDING) {
    logPrefetch(
      "ytm.prefetch_background_dropped",
      `video_id=${videoId} source=${source} reason=pending_limit`,
    );
    logScheduler(
      "ytm.scheduler_item_dropped",
      `video_id=${videoId} source=${source} priority=P${schedulerPriority} reason=pending_limit`,
    );
    return;
  }

  const item: SchedulerItem = {
    videoId,
    priority: schedulerPriority,
    source,
    enqueueTs: now,
    lastSeenTs: now,
    state: "pending",
    attempts: 0,
    requestId: null,
    ipcSettled: false,
    visibleDesired: source === "visible_window",
    retryTimer: null,
    busyRetries: 0,
  };
  schedulerItems.set(videoId, item);
  pendingBackground.push(videoId);
  const counts = schedulerCounts();
  logScheduler(
    "ytm.scheduler_item_enqueued",
    `video_id=${videoId} source=${source} priority=P${schedulerPriority} pending=${counts.pending} active_background=${counts.active_background}`,
  );
  drainBackgroundScheduler();
}

function dispatchImmediate(videoId: string, schedulerPriority: SchedulerPriority, source: string) {
  const now = Date.now();
  const existing = schedulerItems.get(videoId);
  if (existing) {
    existing.lastSeenTs = now;
    if (schedulerPriority < existing.priority) {
      const prev = existing.priority;
      existing.priority = schedulerPriority;
      logScheduler(
        "ytm.scheduler_item_promoted",
        `video_id=${videoId} from=P${prev} to=P${schedulerPriority} source=${source}`,
      );
    }
    existing.source = source;
    // If already dispatched, avoid duplicate IPC/work except P0 explicit Play must always be allowed through.
    if (existing.state === "dispatched") {
      if (schedulerPriority === 0) {
        logScheduler(
          "ytm.scheduler_item_promoted",
          `video_id=${videoId} from=P${existing.priority} to=P0 source=${source} reason=explicit_play_override`,
        );
        existing.priority = Math.min(existing.priority, schedulerPriority) as SchedulerPriority;
        existing.source = source;
        // P0 explicit Play must reach the backend even if a background dispatch is in flight;
        // the backend dedupes via the in-flight map so no duplicate extraction occurs.
        dispatchItem(existing, false);
        return;
      } else {
        logScheduler(
          "ytm.scheduler_item_deduped",
          `video_id=${videoId} source=${source} priority=P${existing.priority} state=dispatched`,
        );
        return;
      }
    }
    if (existing.state === "pending") removeFromPendingBackground(videoId);
  }

  const item: SchedulerItem = existing ?? {
    videoId,
    priority: schedulerPriority,
    source,
    enqueueTs: now,
    lastSeenTs: now,
    state: "pending",
    attempts: 0,
    requestId: null,
    ipcSettled: false,
    visibleDesired: false,
    retryTimer: null,
    busyRetries: 0,
  };
  if (!existing) schedulerItems.set(videoId, item);
  item.priority = Math.min(item.priority, schedulerPriority) as SchedulerPriority;
  item.source = source;
  // P0/P1 bypass background admission limits and are never queued behind P2-P4.
  // P0 explicit Play must never be suppressed (even if recently dispatched as background).
  logScheduler(
    "ytm.scheduler_item_enqueued",
    `video_id=${videoId} source=${source} priority=P${item.priority} immediate=1 pending=${schedulerCounts().pending} active_background=${schedulerCounts().active_background}`,
  );
  dispatchItem(item, false);
}

function dropObsoleteVisiblePending() {
  const desired = new Set(desiredVisiblePrefetch);
  for (let i = pendingBackground.length - 1; i >= 0; i--) {
    const id = pendingBackground[i];
    const item = schedulerItems.get(id);
    if (!item || item.state !== "pending") continue;
    if (item.source === "visible_window" && !desired.has(id)) {
      pendingBackground.splice(i, 1);
      item.state = "dropped";
      schedulerItems.delete(id);
      logPrefetch("ytm.prefetch_visible_dropped", `video_id=${id} source=visible_window reason=obsolete_pending`);
      logScheduler(
        "ytm.scheduler_item_dropped",
        `video_id=${id} source=visible_window priority=P${item.priority} reason=obsolete_pending`,
      );
    }
  }
}

function syncVisiblePrefetchQueue() {
  // Keep desired visible targets as P2 pending items; drop obsolete pending visibility work.
  dropObsoleteVisiblePending();

  const desired = new Set(desiredVisiblePrefetch);
  for (const id of desiredVisiblePrefetch) {
    const existing = schedulerItems.get(id);
    if (existing) {
      existing.lastSeenTs = Date.now();
      existing.visibleDesired = true;
      if (existing.state === "dropped") existing.state = "pending";
      if (existing.state === "dispatched") continue;
      if (existing.priority > 2) {
        const prev = existing.priority;
        existing.priority = 2;
        logScheduler("ytm.scheduler_item_promoted", `video_id=${id} from=P${prev} to=P2 source=visible_window`);
      }
      if (isBackgroundSchedulerPriority(existing.priority) && !pendingBackground.includes(id)) {
        if (pendingBackground.length < MAX_BACKGROUND_PENDING) pendingBackground.push(id);
      }
      continue;
    }
    // Respect 1500ms dedupe for background re-admission attempts.
    if (shouldDedupeIntent(id, "background", "visible_window", 2)) continue;
    enqueueBackgroundItem(id, 2, "visible_window");
  }

  // Mark non-desired visible items so they don't re-qualify as visibleDesired.
  for (const [id, item] of schedulerItems) {
    if (item.source === "visible_window" && !desired.has(id)) item.visibleDesired = false;
  }
  drainBackgroundScheduler();
}

/** Prefetch a bounded set of currently visible YTM video IDs (virtualized window). No hover required. */
export function prefetchVisibleYtDlpTracks(videoIds: string[]) {
  const seen = new Set<string>();
  const bounded: string[] = [];
  for (const id of videoIds) {
    if (!id || seen.has(id)) continue;
    seen.add(id);
    bounded.push(id);
    if (bounded.length >= MAX_VISIBLE_PREFETCH_TARGETS) break;
  }
  desiredVisiblePrefetch = bounded;
  if (visiblePrefetchTimer) clearTimeout(visiblePrefetchTimer);
  visiblePrefetchTimer = setTimeout(() => {
    visiblePrefetchTimer = null;
    syncVisiblePrefetchQueue();
  }, VISIBLE_PREFETCH_SETTLE_MS);
  return () => {
    if (desiredVisiblePrefetch !== bounded) return;
    if (visiblePrefetchTimer) clearTimeout(visiblePrefetchTimer);
    visiblePrefetchTimer = null;
    desiredVisiblePrefetch = [];
    dropObsoleteVisiblePending();
  };
}

export function requestYtDlpPrefetch(
  videoId: string,
  priority: "high" | "background" = "background",
  source = "unspecified",
) {
  if (!videoId) return;
  const schedulerPriority = priorityFromRequest(source, priority);
  if (shouldDedupeIntent(videoId, priority, source, schedulerPriority)) return;

  // P0: explicit Play bypasses all background admission limits and is never delayed/queued.
  if (schedulerPriority === 0) {
    dispatchImmediate(videoId, 0, source || "high_priority_play");
    return;
  }
  // P1: queue-next retains immediate dispatch behavior (not limited by visibility/hover background budget).
  if (schedulerPriority === 1) {
    dispatchImmediate(videoId, 1, source || "queue_next");
    return;
  }
  // P2/P3/P4: bounded progressive background scheduling (only P2 connected in this phase).
  enqueueBackgroundItem(videoId, schedulerPriority, source);
}

/** Schedule a short dwell, returning a cancellation function for work still waiting to dispatch. */
export function scheduleHoverYtDlpPrefetch(videoId: string, source: "hover" | "focus" = "hover") {
  if (!videoId) return;
  const key = `${source}:${videoId}`;
  // Reset dwell for same target and mark as most recent (Map insertion order).
  const existingTimer = pendingHoverPrefetch.get(key);
  if (existingTimer) {
    clearTimeout(existingTimer);
    pendingHoverPrefetch.delete(key);
  }

  // When full, evict only the least-recent pending entry (not yet sent to backend).
  if (pendingHoverPrefetch.size >= MAX_PENDING_HOVER_PREFETCH) {
    const oldest = pendingHoverPrefetch.keys().next().value as string | undefined;
    if (oldest) {
      const timer = pendingHoverPrefetch.get(oldest);
      if (timer) clearTimeout(timer);
      pendingHoverPrefetch.delete(oldest);
      const [oldSource, oldVideoId] = oldest.split(":");
      logPrefetch("ytm.prefetch_hover_dropped", `video_id=${oldVideoId} source=${oldSource} reason=global_limit`);
    }
  }

  logPrefetch("ytm.prefetch_hover_scheduled", `video_id=${videoId} source=${source} dwell_ms=${HOVER_PREFETCH_DWELL_MS}`);
  let queued: SchedulerItem | undefined;
  const timer = setTimeout(() => {
    pendingHoverPrefetch.delete(key);
    requestYtDlpPrefetch(videoId, "background", source);
    queued = schedulerItems.get(videoId);
  }, HOVER_PREFETCH_DWELL_MS);
  pendingHoverPrefetch.set(key, timer);
  return () => {
    if (pendingHoverPrefetch.get(key) === timer) {
      clearTimeout(timer);
      pendingHoverPrefetch.delete(key);
    }
    if (queued?.state !== "pending" || queued.source !== source || schedulerItems.get(videoId) !== queued) return;
    if (queued.visibleDesired && desiredVisiblePrefetch.includes(videoId)) queued.source = "visible_window";
    else removeWorkItem(videoId);
  };
}

/** Prefetch next 1-2 YouTube Music tracks in queue. Bounded, deduped, and idempotent per position. */
const QUEUE_PREFETCH_AHEAD = 2;
let lastQueuePrefetchKey = "";
export function prefetchUpcomingYtmTracks(queue: PlayerTrack[], index: number) {
  const repeat = usePlayerStore.getState().repeat;
  const upcoming = new Set<string>();
  for (let offset = 1; offset <= QUEUE_PREFETCH_AHEAD && repeat !== "one" && queue.length; offset++) {
    const next = queue[repeat === "all" ? (index + offset) % queue.length : index + offset];
    if (!next || next.id === queue[index]?.id) continue;
    const source = next.source;
    if (source.kind === "catalog" && source.provider === "youtubemusic") upcoming.add(source.providerId);
  }
  // Also cancel retries whose Busy response is still on its way from Rust.
  for (const [id, item] of schedulerItems) {
    if (item.priority === 1 && !upcoming.has(id)) {
      removeWorkItem(id);
      recentYtDlpPrefetch.delete(id);
    }
  }
  const key = [...upcoming].join("|");
  if (key === lastQueuePrefetchKey) return;
  lastQueuePrefetchKey = key;
  for (const id of upcoming) requestYtDlpPrefetch(id, "background", "queue_next");
}

import { playTiming, type AudioEngine } from "@/playback/engine";
import { HtmlEngine, readStoredVolume, storeVolume } from "@/playback/htmlEngine";
import { prepareMpv } from "@/playback/mpvEngine";
import type { PlaybackContext, PlayerTrack } from "@/playback/types";
import { recommendTracks, recordingKeys } from "@/playback/recommendations";

export type PlayerStatus = "idle" | "loading" | "playing" | "paused" | "error";
export type RepeatMode = "off" | "all" | "one";

/** After this many tracks in a row fail, stop skipping ahead and show the error. */
const MAX_AUTO_SKIPS = 3;

/** How many tracks remaining in the queue before we automatically fetch more. */
const AUTOREFILL_THRESHOLD = 3;

/** How many tracks to fetch at a time when auto-refilling. */
const AUTOREFILL_COUNT = 10;

interface PlayerState {
  queue: PlayerTrack[];
  /** Immutable selection. Queue entries outside this and recommendations are manual. */
  original: PlayerTrack[];
  context: PlaybackContext | null;
  recommendations: Map<PlayerTrack, string>;
  dismissed: Set<string>;
  round: number;
  refillStatus: "idle" | "loading" | "empty" | "error" | "cleared";
  refreshRecommendations: () => void;
  index: number;
  status: PlayerStatus;
  error: string | null;
  volume: number;
  muted: boolean;
  repeat: RepeatMode;
  shuffle: boolean;
  /** Whether autoplay is enabled. When on, the queue is automatically extended. */
  autoplay: boolean;
  /** Whether playback has finished (no more tracks and not repeating). */
  finished: boolean;
  /** Which audio engine is in use: mpv (native) or the browser fallback. Null until chosen. */
  engine: "mpv" | "html" | null;
  /** Selects and attaches the playback engine before the first explicit Play request. */
  prepareEngine: () => void;
  playQueue: (tracks: PlayerTrack[], startIndex?: number, options?: { shuffle?: boolean; context?: PlaybackContext }) => void;
  toggle: () => void;
  next: () => void;
  previous: () => void;
  seek: (ms: number) => void;
  setVolume: (volume: number) => void;
  toggleMute: () => void;
  cycleRepeat: () => void;
  toggleShuffle: () => void;
  setAutoplay: (enabled: boolean) => void;
  restoreAutoplay: () => Promise<void>;
  addTracks: (tracks: PlayerTrack[], position?: number) => void;
  removeTrack: (index: number) => void;
  moveTrack: (fromIndex: number, toIndex: number) => void;
  clearUpcoming: () => void;
  /** Ensures the queue has enough tracks when autoplay is on. Call from handleEnded. */
  ensureQueueHasTracks: () => Promise<void>;
}

interface Progress {
  positionMs: number;
  /** The real length of what is playing, as reported by the audio engine itself. */
  durationMs: number;
}

/** Playback position lives in its own store so ticking doesn't re-render the queue UI. */
export const useProgressStore = create<Progress>(() => ({ positionMs: 0, durationMs: 0 }));

// Transient samples only. Even identical readings (including silence) indicate a live meter.
export const audioLevels = createStore<{ db: number | null }>(() => ({ db: null }));

function shuffled<T>(items: T[]): T[] {
  const a = [...items];
  for (let i = a.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [a[i], a[j]] = [a[j], a[i]];
  }
  return a;
}

let engine: AudioEngine | null = null;
let enginePromise: Promise<AudioEngine> | null = null;
let loadToken = 0;
let starting = false;
let consecutiveFailures = 0;
let skipTimer: ReturnType<typeof setTimeout> | undefined;
let autoplayVersion = 0;
let savedAutoplay = true;
let autoplayWrites = Promise.resolve();
let volumeVersion = 0;
let listening: { track: PlayerTrack; owner: string; context: PlaybackContext | null } | null = null;

function beginListening(track: PlayerTrack | null, context: PlaybackContext | null) {
  listening = !track || useSettingsStore.getState().privateSession ? null
    : { track, context: usePlayerStore.getState().original.includes(track) ? context : null, owner: useTasteStore.getState().owner };
}

function finishListening(completed: boolean) {
  const entry = listening;
  listening = null;
  if (!entry || useSettingsStore.getState().privateSession) return;
  const { track, context, owner } = entry;
  const { positionMs, durationMs } = useProgressStore.getState();
  const quick = positionMs < 15000 && (!durationMs || positionMs < durationMs * 0.25);
  try {
    const outcome = completed ? "completed" : quick ? "skipped" : "played";
    const taste = useTasteStore.getState();
    if (taste.status === "ready" && taste.owner === owner) {
      const collection = context?.kind === "album" || context?.kind === "playlist" ? context.kind : undefined;
      void taste.save({ activity: learn(taste.profile.activity, [track], outcome, collection) }, false);
    }
    useListeningHistoryStore.getState().finish(track, outcome);
  } catch (error) {
    toast("Could not save listening preferences: " + errorMessage(error), "error");
  }
}

function playable(track: PlayerTrack) {
  return track.source.kind === "local" ? !!track.source.filePath : track.source.kind === "catalog" && track.source.playback === "full";
}

function withoutUpcomingRecommendations({ queue, index, recommendations }: PlayerState) {
  const kept = queue.filter((track, i) => i <= index || !recommendations.has(track));
  const reasons = new Map(recommendations);
  for (const track of queue.slice(index + 1)) reasons.delete(track);
  return { queue: kept, recommendations: reasons };
}

/** The provider play being measured, for providers that require every play reported. */
let activePlay: { providerId: string; releaseId: string | null } | null = null;

function beginReport(track: PlayerTrack) {
  const s = track.source;
  activePlay =
    s.kind === "catalog" && s.provider === "massive" ? { providerId: s.providerId, releaseId: s.releaseId ?? null } : null;
}

function finishReport(endReason: "naturalEnd" | "userSkipped" | "other") {
  const play = activePlay;
  activePlay = null;
  if (!play) return;
  const seconds = Math.max(0, Math.round(useProgressStore.getState().positionMs / 1000));
  catalogApi
    .reportPlay("massive", play.providerId, play.releaseId, seconds, endReason)
    .catch((e) => console.warn("Could not report the play to MassiveMusic:", errorMessage(e)));
}

let invalidateChangedTransition: (state: PlayerState) => void;

export const usePlayerStore = create<PlayerState>((set, get) => {
  type PendingTransition = {
    from: PlayerTrack;
    to: PlayerTrack;
    index: number;
    token: number;
    revision: number;
    upcomingDurationMs: number | null;
    starting: boolean;
  };
  let transition: PendingTransition | null = null;

  // Going back or looping can turn an already played suggestion into an upcoming one.
  function queuePosition(index: number) {
    const state = get();
    if (index < state.index && (!state.autoplay || state.repeat !== "off")) {
      return { index, ...withoutUpcomingRecommendations({ ...state, index }) };
    }
    return { index };
  }

  function upcomingIndex({ index, queue, repeat }: PlayerState): number {
    if (index < 0 || !queue.length || repeat === "one") return -1;
    return index + 1 < queue.length ? index + 1 : repeat === "all" ? 0 : -1;
  }

  function cancelTransition() {
    if (!transition) return;
    transition = null;
    engine?.crossfade?.cancel();
  }

  function validTransition(candidate: PendingTransition, state: PlayerState) {
    return candidate.token === loadToken && candidate.revision === engine?.crossfade?.revision()
      && state.queue[state.index] === candidate.from
      && upcomingIndex(state) === candidate.index && state.queue[candidate.index] === candidate.to;
  }

  invalidateChangedTransition = (state) => {
    if (transition && !validTransition(transition, state)) cancelTransition();
  };

  function considerTransition(positionMs: number, durationMs: number) {
    const fade = engine?.crossfade;
    const seconds = fade?.seconds();
    if (!fade || !seconds || durationMs <= 0) return;
    const state = get();
    if (state.status !== "playing") return;
    const remaining = durationMs - positionMs;
    if (transition && !validTransition(transition, state)) cancelTransition();
    if (!transition) {
      if (remaining > seconds * 1000 + 8000 || remaining < 150) return;
      const index = upcomingIndex(state);
      if (index === state.index || index < 0) return;
      const from = state.queue[state.index];
      const to = state.queue[index];
      const supportsCrossfade = (track: PlayerTrack) =>
        track.source.kind === "local" || track.source.provider !== "massive";
      if (!from || !to || !supportsCrossfade(from) || !supportsCrossfade(to)) return;
      const candidate: PendingTransition = { from, to, index, token: loadToken, revision: fade.revision(), upcomingDurationMs: null, starting: false };
      transition = candidate;
      void fade.prepare(to).then((durationMs) => {
        if (transition !== candidate) return;
        candidate.upcomingDurationMs = durationMs;
        const progress = useProgressStore.getState();
        considerTransition(progress.positionMs, progress.durationMs);
      });
      return;
    }
    const candidate = transition;
    if (candidate.upcomingDurationMs === null || candidate.starting || remaining < 75) return;
    if (remaining > Math.min(seconds * 1000, candidate.upcomingDurationMs / 2)) return;
    candidate.starting = true;
    void fade.start(() => {
      if (transition !== candidate || !validTransition(candidate, get())) return false;
      transition = null;
      loadToken++;
      clearTimeout(skipTimer);
      finishReport("naturalEnd");
      finishListening(true);
      beginListening(candidate.to, get().context);
      cancelRefill();
      set({ ...queuePosition(candidate.index), finished: false, refillStatus: "idle" });
      const { queue, autoplay } = get();
      useProgressStore.setState({ positionMs: 0, durationMs: candidate.to.durationMs });
      prefetchUpcomingYtmTracks(queue, candidate.index);
      if (autoplay && queue.length - candidate.index - 1 <= AUTOREFILL_THRESHOLD) void get().ensureQueueHasTracks();
      return true;
    }).finally(() => { candidate.starting = false; });
  }

  /** Picks mpv when the backend has it, otherwise the browser fallback, and wires its events. */
  function ensureEngine(): Promise<AudioEngine> {
    enginePromise ??= (async () => {
      const chosen: AudioEngine = (await prepareMpv()) ?? new HtmlEngine();
      await chosen.attach({
        onProgress: (positionMs, durationMs) => {
          const track = get().queue[get().index];
          useProgressStore.setState({ positionMs, durationMs: durationMs > 0 ? durationMs : (track?.durationMs ?? 0) });
          considerTransition(positionMs, durationMs);
        },
        onAudioLevel: (db) => audioLevels.setState({ db }),
        onStatus: (status) => {
          const current = get().status;
          if (status === "playing") {
            consecutiveFailures = 0;
            if (!listening) beginListening(currentTrack(get()), get().context);
            set({ status: "playing", error: null });
          } else if (status === "paused" && (current === "playing" || current === "loading")) {
            set({ status: "paused" });
          } else if (status === "loading" && current === "playing") {
            set({ status: "loading" });
          }
        },
        onEnded: handleEnded,
        onQualityChanged: () => {
          lastQueuePrefetchKey = "";
          recentYtDlpPrefetch.clear();
          const { queue, index } = get();
          prefetchUpcomingYtmTracks(queue, index);
        },
        onError: (message) => {
          const track = get().queue[get().index];
          if (track) fail(track, message);
        },
      });
      // Play sends the latest volume with the track. Only the event listener must be ready.
      engine = chosen;
      set({ engine: chosen.kind });
      return chosen;
    })().catch((error) => {
      enginePromise = null;
      throw error;
    });
    return enginePromise;
  }

  /** Starts the current queue entry on the engine. */
  async function startCurrent(timing = playTiming()) {
    const track = get().queue[get().index];
    if (!track) return;
    waiting = null;
    const token = ++loadToken;
    cancelRefill();
    if (get().refillStatus !== "idle" && get().refillStatus !== "cleared") set({ refillStatus: "idle" });
    starting = true;
    cancelTransition();
    clearTimeout(skipTimer);
    // The previous play ends here (before its position is reset below).
    finishReport("userSkipped");
    finishListening(false);
    if (get().status !== "loading" || get().finished) set({ status: "loading", error: null, finished: false });
    useProgressStore.setState({ positionMs: 0, durationMs: track.durationMs });

    try {
      const eng = engine ?? await ensureEngine();
      if (token !== loadToken) return;

      // Play owns the selected track's extraction so Skip can cancel it. Only prefetch upcoming tracks.
      const playing = eng.play(track, get().volume, timing);
      prefetchUpcomingYtmTracks(get().queue, get().index);
      await playing;
      if (token !== loadToken || get().status === "error") return;
      if (get().muted) void eng.setMuted(true).catch(() => {});
      beginReport(track);

      // If autoplay is on and queue is getting low, start refilling in background.
      const { autoplay, queue, index } = get();
      if (autoplay && queue.length - index - 1 <= AUTOREFILL_THRESHOLD) {
        void get().ensureQueueHasTracks();
      }
    } catch (e) {
      // A newer request replaced this one: not a failure.
      if (token !== loadToken || get().status === "error") return;
      fail(track, errorMessage(e));
    } finally {
      if (token === loadToken) starting = false;
    }
  }

  function fail(track: PlayerTrack, reason: string) {
    listening = null;
    consecutiveFailures++;
    set({ status: "error", error: `Couldn't play "${track.title}": ${reason}` });
    const { index, queue, repeat } = get();
    const hasNext = index < queue.length - 1 || repeat === "all";
    // Skipping ahead only helps when this one track is the problem. A network failure
    // would hit every track, so show it instead of burning through the queue.
    const trackSpecific = !/^(?:Audio engine: )?Network error/.test(reason) && !reason.includes("network connection");
    if (trackSpecific && consecutiveFailures <= MAX_AUTO_SKIPS && repeat !== "one") {
      const token = loadToken;
      const skip = () => {
        if (token !== loadToken || get().status !== "error") return;
        skipTimer = setTimeout(() => {
          if (token === loadToken && get().status === "error") advance();
        }, 1500);
      };
      if (hasNext) skip();
      else if (get().autoplay) void get().ensureQueueHasTracks().then(skip);
    }
  }

  function advance(): boolean {
    const { index, queue, repeat } = get();
    if (queue.length === 0) return false;
    if (index < queue.length - 1) set({ index: index + 1, status: "loading", error: null });
    else if (repeat === "all") set({ ...queuePosition(0), status: "loading", error: null });
    else return false;
    void startCurrent();
    return true;
  }

  let waiting: { ended: boolean; ready: () => void } | null = null;

  function continueQueue(ended: boolean) {
    cancelTransition();
    if (ended) {
      finishReport("naturalEnd");
      finishListening(true);
      if (get().repeat === "one") {
        void startCurrent();
        return;
      }
    }
    if (advance()) return;
    if (!currentTrack(get())) return;
    const token = loadToken;
    const stop = () => {
      if (!ended) void engine?.pause().catch(() => {});
      set({ status: "paused", finished: ended });
      if (ended) useProgressStore.setState({ positionMs: 0 });
    };
    if (!get().autoplay || get().refillStatus === "cleared" || get().repeat !== "off") return stop();
    const ready = () => {
      if (waiting?.ready !== ready || token !== loadToken) return;
      if (ended && (refill || refillTimer) && get().index === get().queue.length - 1) return;
      waiting = null;
      if (!advance()) stop();
    };
    waiting = { ended, ready };
    if (ended) set({ status: "loading" });
    if (refillTimer) cancelRefill();
    void get().ensureQueueHasTracks().then(ready);
  }

  function handleEnded() {
    continueQueue(true);
  }

  function applyAutoplay(autoplay: boolean) {
    cancelRefill();
    set({ autoplay, refillStatus: "idle", ...(!autoplay && withoutUpcomingRecommendations(get())) });
    if (autoplay && currentTrack(get())) void get().ensureQueueHasTracks().then(waiting?.ready);
    else waiting?.ready();
  }

  function fill(refresh = false): Promise<void> {
    const state = get();
    const current = currentTrack(state);
    if (!state.autoplay || !current || state.repeat !== "off" || state.refillStatus === "cleared") return Promise.resolve();
    if (refill) return refill.promise;
    if (!refresh && (refillTimer || state.queue.length - state.index - 1 > AUTOREFILL_THRESHOLD)) return Promise.resolve();
    const controller = new AbortController();
    const { signal } = controller;
    const exclude = new Set(state.dismissed);
    for (const t of state.queue) for (const key of recordingKeys(t)) exclude.add(key);
    const tail = refresh ? withoutUpcomingRecommendations(state).queue.at(-1)! : state.queue.at(-1)!;
    const promise = recommendTracks({
      current, tail, continuingRadio: state.recommendations.has(current),
      original: state.original, context: state.context, exclude, signal,
      limit: AUTOREFILL_COUNT, round: state.round,
    }).then((results) => {
      if (signal.aborted || currentTrack(get()) !== current) return;
      // Re-read after I/O: edits made while fetching always win.
      const live = get();
      const blocked = new Set(live.dismissed);
      for (const t of live.queue) for (const key of recordingKeys(t)) blocked.add(key);
      const next = refresh ? withoutUpcomingRecommendations(live) : live;
      const dismissed = new Set(live.dismissed);
      if (refresh) {
        for (const t of live.queue.slice(live.index + 1)) {
          if (live.recommendations.has(t)) for (const key of recordingKeys(t)) dismissed.add(key);
        }
      }
      const queue = [...next.queue];
      const recommendations = new Map(next.recommendations);
      for (const { track, reason } of results) {
        const keys = recordingKeys(track);
        if (!playable(track) || keys.some((key) => blocked.has(key))) continue;
        keys.forEach((key) => blocked.add(key));
        const entry = { ...track };
        queue.push(entry);
        recommendations.set(entry, reason);
      }
      refillRetries = 0;
      const added = queue.length - next.queue.length;
      set({ ...(added > 0 && { queue, recommendations, dismissed }), round: live.round + 1,
        refillStatus: added > 0 ? "idle" : "empty" });
      perfLogEvent(crypto.randomUUID(), null, "queue.extended", JSON.stringify({ added }));
    }).catch(() => {
      if (signal.aborted || currentTrack(get()) !== current) return;
      set({ refillStatus: "error" });
      if (refillRetries < REFILL_MAX_RETRIES) {
        const delay = Math.min(REFILL_MAX_DELAY_MS, REFILL_BASE_DELAY_MS * 2 ** refillRetries++);
        refillTimer = setTimeout(() => {
          refillTimer = null;
          void fill(refresh).then(waiting?.ready);
        }, delay);
      } else {
        refillRetries = 0;
      }
    }).finally(() => {
      if (refill?.controller === controller) refill = null;
    });
    refill = { controller, promise };
    set({ refillStatus: "loading" });
    return promise;
  }

  return {
    queue: [],
    original: [],
    context: null,
    recommendations: new Map(),
    dismissed: new Set(),
    round: 0,
    refillStatus: "idle",
    index: -1,
    status: "idle",
    error: null,
    volume: readStoredVolume(),
    muted: false,
    repeat: "off",
    shuffle: false,
    autoplay: true,
    finished: false,
    engine: null,
    prepareEngine: () => {
      void ensureEngine().catch((error) => {
        console.warn("Could not prepare the playback engine:", errorMessage(error));
      });
    },

    playQueue: (tracks, startIndex = 0, options) => {
      const timing = playTiming();
      const state = get();
      consecutiveFailures = 0;
      if (tracks === state.queue && !options) {
        if (!tracks[startIndex]) return;
        set({ ...queuePosition(startIndex), status: "loading", error: null });
        void startCurrent(timing);
        return;
      }
      const accepted = tracks.filter(playable);
      if (!accepted.length) return;
      const selected = Number.isInteger(startIndex) ? Math.min(Math.max(0, startIndex), tracks.length - 1) : 0;
      const index = Math.min(accepted.length - 1, tracks.slice(0, selected).filter(playable).length);
      // A repeated playlist slot still needs its own identity when moved or removed.
      const original = accepted.map((track) => ({ ...track }));
      const context: PlaybackContext = options?.context ?? (original.length === 1
        ? { kind: "track", title: original[0].title } : { kind: "playlist", title: "Queue" });
      const shuffle = options?.shuffle ?? false;
      let queue = shuffle ? shuffled(original) : original;
      if (context.kind === "artist") {
        const history = useListeningHistoryStore.getState().tracks;
        const recent = new Map(history.map((t, i) => [t.id, history.length - i]));
        if (!shuffle) queue = [...original].sort((a, b) => (recent.get(a.id) ?? 0) - (recent.get(b.id) ?? 0));
        if (state.autoplay && state.repeat === "off") queue = queue.slice(0, 2);
      }
      cancelRefill();
      set({ original, context, queue, shuffle, index: shuffle || context.kind === "artist" ? 0 : index,
        dismissed: new Set(), recommendations: new Map(), round: 0, refillStatus: "idle", status: "loading", error: null });
      void startCurrent(timing);
    },

    toggle: () => {
      const { status, queue, index } = get();
      const ended = waiting?.ended;
      waiting = null;
      if (ended) {
        set({ status: "paused", finished: true });
        useProgressStore.setState({ positionMs: 0 });
      } else if (status === "loading" && starting) {
        // A pending load unpauses mpv on submission. Cancel it and restart on Resume.
        ++loadToken;
        starting = false;
        void engine?.stop().catch((error) => toast(errorMessage(error), "error"));
        set({ status: "paused", finished: true });
      } else if (status === "playing" || status === "loading") {
        const token = loadToken;
        void engine?.pause().catch((error) => {
          if (token === loadToken) {
            set({ status });
            toast(errorMessage(error), "error");
          }
        });
        set({ status: "paused" });
      } else if (status === "paused" && !get().finished) {
        void engine?.resume().catch((error) => toast(errorMessage(error), "error"));
      } else if (queue[index]) {
        void startCurrent();
      }
    },

    next: () => continueQueue(waiting?.ended ?? false),

    previous: () => {
      if (waiting?.ended) set({ finished: true });
      waiting = null;
      cancelTransition();
      const { index, queue } = get();
      if (index < 0) return;
      // Like most players: restart the song unless it has only just begun.
      if (useProgressStore.getState().positionMs > 3000 || index === 0) {
        if (queue[index] && (get().status === "error" || get().finished)) {
          void startCurrent();
        } else {
          void engine?.seek(0).catch(() => {});
          useProgressStore.setState({ positionMs: 0 });
        }
        return;
      }
      set({ ...queuePosition(index - 1), status: "loading", error: null });
      void startCurrent();
    },

    seek: (ms) => {
      if (waiting?.ended) set({ status: "paused", finished: true });
      waiting = null;
      cancelTransition();
      void engine?.seek(ms).catch(() => {});
      useProgressStore.setState({ positionMs: Math.max(0, ms) });
    },

    setVolume: (volume) => {
      if (!Number.isFinite(volume) || volume < 0 || volume > 1) return;
      const version = ++volumeVersion;
      try {
        storeVolume(volume);
      } catch {
        toast("Could not save your output volume.", "error");
      }
      set({ volume, muted: false });
      if (engine) {
        void engine.setVolume(volume).then(() => {
          if (version === volumeVersion) return engine?.setMuted(false);
        }).catch((error) => {
          if (version === volumeVersion) toast(`Could not apply output volume: ${String(error)}`, "error");
        });
      }
    },

    toggleMute: () => {
      const muted = !get().muted;
      void engine?.setMuted(muted).catch(() => {});
      set({ muted });
    },

    cycleRepeat: () => {
      const state = get();
      const repeat = state.repeat === "off" ? "all" : state.repeat === "all" ? "one" : "off";
      cancelRefill();
      set({ repeat, ...withoutUpcomingRecommendations(state), refillStatus: "idle" });
      if (waiting?.ended && repeat === "one") void startCurrent();
      else waiting?.ready();
      if (repeat === "off") void fill();
    },

    toggleShuffle: () => {
      const { queue, original, index, shuffle } = get();
      const remaining = new Set(queue.slice(index + 1));
      const ordered = original.filter((t) => remaining.has(t));
      const slots = new Set(ordered);
      const replacement = shuffle ? ordered : shuffled(ordered);
      let i = 0;
      set({ shuffle: !shuffle, queue: queue.map((t, at) => at > index && slots.has(t) ? replacement[i++] : t) });
    },

    restoreAutoplay: async () => {
      const version = autoplayVersion;
      if (version !== 0) return;
      try {
        const value = await catalogApi.getProviderSetting("queue.autoplay");
        if (autoplayVersion !== version || value == null) return;
        if (value !== "0" && value !== "1") throw new Error("Invalid saved autoplay value");
        savedAutoplay = value === "1";
        applyAutoplay(savedAutoplay);
      } catch (error) {
        toast(`Could not restore autoplay: ${String(error)}`, "error");
      }
    },

    setAutoplay: (enabled) => {
      applyAutoplay(enabled);
      const version = ++autoplayVersion;
      autoplayWrites = autoplayWrites.then(async () => {
        await catalogApi.setProviderSetting("queue.autoplay", enabled ? "1" : "0");
        savedAutoplay = enabled;
      }).catch((error) => {
        if (version !== autoplayVersion) return;
        applyAutoplay(savedAutoplay);
        toast(`Could not save autoplay: ${String(error)}`, "error");
      });
    },

    addTracks: (tracks, position) => {
      const state = get();
      const scheduled = new Map(state.queue.slice(state.index + 1)
        .filter((t) => !state.recommendations.has(t)).map((t) => [t.id, t]));
      const seen = new Set<string>();
      const moved = new Set<PlayerTrack>();
      const accepted: PlayerTrack[] = [];
      for (const track of tracks) {
        if (!playable(track) || seen.has(track.id)) continue;
        seen.add(track.id);
        const existing = scheduled.get(track.id);
        if (existing && position === undefined) continue;
        if (existing) moved.add(existing);
        accepted.push({ ...track });
      }
      if (!accepted.length) return;
      const taste = useTasteStore.getState();
      if (taste.status === "ready" && !useSettingsStore.getState().privateSession) {
        const added = accepted.filter((track) => !scheduled.has(track.id));
        if (added.length) void taste.save({ activity: learn(taste.profile.activity, added, "queued") }, false);
      }
      const keys = new Set(accepted.flatMap(recordingKeys));
      const recommendations = new Map(state.recommendations);
      const queue = state.queue.filter((track, i) => {
        if (i > state.index && moved.has(track)) return false;
        if (i <= state.index || !recommendations.has(track) || !recordingKeys(track).some((k) => keys.has(k))) return true;
        recommendations.delete(track);
        return false;
      });
      const firstSmart = queue.findIndex((t, i) => i > state.index && recommendations.has(t));
      const end = firstSmart < 0 ? queue.length : firstSmart;
      const at = Math.max(state.index + 1, Math.min(Number.isInteger(position) ? position! : end, end));
      queue.splice(at, 0, ...accepted);
      set({ queue, recommendations });
      waiting?.ready();
    },

    /** Remove the track at the given index from the queue. */
    removeTrack: (index) => {
      const state = get();
      if (!Number.isInteger(index) || index < 0 || index >= state.queue.length) return;
      const wrap = index === state.index && index === state.queue.length - 1 && state.repeat === "all" && index > 0;
      const replaceCurrent = index === state.index && (index < state.queue.length - 1 || wrap)
        && (state.status === "playing" || state.status === "loading");
      const queue = [...state.queue];
      const [removed] = queue.splice(index, 1);
      const recommendations = new Map(state.recommendations);
      recommendations.delete(removed);
      const dismissed = new Set([...state.dismissed, ...recordingKeys(removed)]);
      if (index === state.index) {
        waiting = null;
        cancelRefill();
      }
      set({ queue, recommendations, dismissed,
        index: wrap ? 0 : index < state.index ? state.index - 1 : Math.min(state.index, queue.length - 1),
        ...(index === state.index && { finished: false, status: replaceCurrent ? "loading" as const : "idle" as const,
          refillStatus: "idle" as const, error: null }),
        ...(!queue.length && { original: [], context: null }),
      });
      const s = get();
      if (index === state.index) {
        if (replaceCurrent) {
          void startCurrent();
        } else {
          loadToken++;
          starting = false;
          clearTimeout(skipTimer);
          finishReport("userSkipped");
          finishListening(false);
          void engine?.stop().catch((error) => console.warn("Could not stop the removed track:", errorMessage(error)));
          useProgressStore.setState({ positionMs: 0, durationMs: s.queue[s.index]?.durationMs ?? 0 });
        }
      }
      if (index > state.index) void fill();
    },

    moveTrack: (from, to) => {
      const state = get();
      if (!Number.isInteger(from) || !Number.isInteger(to) || !state.queue[from] || !state.queue[to] || from === to) return;
      const queue = [...state.queue];
      const [track] = queue.splice(from, 1);
      queue.splice(to, 0, track);
      const index = state.index === -1 ? -1 : queue.indexOf(state.queue[state.index]);
      // Moving a suggestion into the selected music pins it as a manual choice.
      const recommendations = new Map(state.recommendations);
      if (recommendations.has(track) && !recommendations.has(state.queue[to])) recommendations.delete(track);
      if (!recommendations.has(track) && recommendations.has(state.queue[to])) return;
      const changed = from <= state.index || to <= state.index;
      if (changed) cancelRefill();
      set({ queue, index, recommendations, ...(changed && { refillStatus: "idle" as const }) });
    },

    clearUpcoming: () => {
      cancelRefill();
      const state = get();
      const { recommendations } = withoutUpcomingRecommendations(state);
      const queue = state.queue.slice(0, state.index + 1);
      set({ queue, recommendations, refillStatus: "cleared", ...(!queue.length && { context: null, original: [] }) });
      waiting?.ready();
    },

    refreshRecommendations: () => {
      cancelRefill();
      set({ refillStatus: "idle" });
      void fill(true).then(waiting?.ready);
    },

    ensureQueueHasTracks: () => fill(),
  };
});

usePlayerStore.subscribe((state, previous) => {
  if (state.queue !== previous.queue || state.index !== previous.index || state.repeat !== previous.repeat) {
    invalidateChangedTransition(state);
    if (state.status !== "loading" || currentTrack(state) === currentTrack(previous)) {
      prefetchUpcomingYtmTracks(state.queue, state.index);
    }
  }
});

export const currentTrack = (s: PlayerState): PlayerTrack | null => s.queue[s.index] ?? null;
