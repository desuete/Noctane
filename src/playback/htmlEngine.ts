import { catalogApi } from "@/services/catalogApi";
import { errorMessage } from "@/services/libraryApi";
import { perfLogEvent } from "@/services/perfApi";
import { assetUrl } from "@/utils/assets";
import { playTiming, type PlayTiming, type AudioEngine, type EngineHandlers } from "./engine";
import type { PlayerTrack } from "./types";

const VOLUME_KEY = "noctane.volume";

export function readStoredVolume(): number {
  try {
    const raw = localStorage.getItem(VOLUME_KEY);
    const v = Number(raw);
    return raw !== null && Number.isFinite(v) && v >= 0 && v <= 1 ? v : 0.8;
  } catch {
    return 0.8;
  }
}

export function storeVolume(volume: number) {
  localStorage.setItem(VOLUME_KEY, String(volume));
}

/**
 * The fallback engine, used only when mpv isn't available: the browser audio element.
 * It plays local files and providers whose streams are plain URLs; providers that need a
 * credential header (SoundCloud) refuse here with a clear message.
 */
export class HtmlEngine implements AudioEngine {
  readonly kind = "html" as const;
  private audio = new Audio();
  private handlers: EngineHandlers | null = null;
  /** Identifies the current `play`; stale async work compares against it. */
  private token = 0;
  private loading = false;
  private retryNetwork?: () => Promise<void>;

  constructor() {
    this.audio.preload = "auto";
    this.audio.volume = readStoredVolume();
  }

  attach(handlers: EngineHandlers): void {
    this.handlers = handlers;
    const a = this.audio;
    a.addEventListener("playing", () => {
      if (a.paused || !a.getAttribute("src")) return;
      this.loading = false;
      handlers.onStatus("playing");
    });
    a.addEventListener("waiting", () => handlers.onStatus("loading"));
    a.addEventListener("pause", () => !a.ended && !this.loading && handlers.onStatus("paused"));
    a.addEventListener("timeupdate", () => this.progress());
    a.addEventListener("durationchange", () => this.progress());
    a.addEventListener("ended", () => !this.loading && handlers.onEnded());
    a.addEventListener("error", () => {
      if (this.loading || !a.error || !a.getAttribute("src")) return;
      if (a.error.code !== MediaError.MEDIA_ERR_NETWORK || !this.retryNetwork) {
        handlers.onError(this.mediaError());
        return;
      }
      const token = this.token;
      this.loading = true;
      handlers.onStatus("loading");
      void this.retryNetwork().catch((error) => {
        if (token === this.token) handlers.onError(errorMessage(error));
      });
      this.retryNetwork = undefined;
    });
  }

  private progress() {
    const d = this.audio.duration;
    this.handlers?.onProgress(this.audio.currentTime * 1000, Number.isFinite(d) ? d * 1000 : 0);
  }

  private mediaError() {
    const code = this.audio.error?.code;
    return (
      code === MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED
        ? "the audio source is unavailable or unsupported"
        : code === MediaError.MEDIA_ERR_NETWORK
          ? "the network connection was lost"
          : "the audio could not be decoded"
    );
  }

  async play(track: PlayerTrack, volume: number, timing: PlayTiming = playTiming()): Promise<void> {
    const token = ++this.token;
    // Stop the previous track right away, so its `ended` can't advance the new queue.
    this.loading = true;
    this.retryNetwork = undefined;
    this.audio.pause();
    this.audio.removeAttribute("src");
    this.audio.volume = volume;
    const source = track.source;
    const start = async (rejected?: string, position = 0): Promise<void> => {
      const dispatch = performance.now();
      const src = source.kind === "local"
        ? assetUrl(source.filePath)
        : (await catalogApi.playback(source.provider, source.providerId, rejected)).url;
      if (token !== this.token) return;
      const resolved = performance.now();
      this.audio.src = src;
      if (position > 0) this.audio.currentTime = position;
      // Some WebViews fire a media error before settling the pending play promise.
      let failed!: () => void;
      try {
        await new Promise<void>((resolve, reject) => {
          failed = () => reject(new Error(this.mediaError()));
          this.audio.addEventListener("error", failed);
          this.audio.play().then(resolve, reject);
        });
      } catch (error) {
        if (token !== this.token) return;
        if (!this.audio.error) throw new Error(errorMessage(error));
        if (rejected !== undefined || source.kind === "local" || this.audio.error.code === MediaError.MEDIA_ERR_ABORTED) {
          throw new Error(this.mediaError());
        }
        return start(src);
      } finally {
        this.audio.removeEventListener("error", failed);
      }
      if (token !== this.token) return;
      if (source.kind === "catalog" && rejected === undefined) {
        this.retryNetwork = () => start(src, this.audio.currentTime);
      }
      const now = performance.now();
      perfLogEvent(crypto.randomUUID(), source.kind === "catalog" ? source.provider : null,
        position > 0 ? "playback.html_resumed" : "playback.html_playing", JSON.stringify({
          retried: rejected !== undefined,
          action_to_dispatch_ms: dispatch - timing.actionAt,
          resolve_ms: resolved - dispatch,
          load_ms: now - resolved,
          click_to_playing_ms: timing.clickAt !== undefined ? now - timing.clickAt : undefined,
        }));
    };
    await start();
  }

  async pause() {
    this.audio.pause();
  }
  async resume() {
    await this.audio.play();
  }
  async stop() {
    this.token++;
    this.retryNetwork = undefined;
    this.audio.pause();
    this.audio.removeAttribute("src");
  }
  async seek(positionMs: number) {
    if (Number.isFinite(this.audio.duration)) this.audio.currentTime = Math.max(0, positionMs / 1000);
  }
  async setVolume(volume: number) {
    this.audio.volume = volume;
    this.audio.muted = false;
  }
  async setMuted(muted: boolean) {
    this.audio.muted = muted;
  }
}
