import type { PlayerTrack } from "./types";

export type EngineStatus = "idle" | "loading" | "playing" | "paused";

export interface PlayTiming {
  actionAt: number;
  clickAt?: number;
}

export function playTiming(): PlayTiming {
  const actionAt = performance.now();
  // Only attribute a click while its handler is running. Autoplay and shortcuts have no click.
  const event = window.event;
  const clickAt = event && (event.type === "click" || event.type === "dblclick")
    && event.timeStamp > 0 && event.timeStamp <= actionAt ? event.timeStamp : undefined;
  return { actionAt, clickAt };
}

/** What an audio engine reports back to the player store. */
export interface EngineHandlers {
  /** Real playback position and the real length of what is playing. */
  onProgress: (positionMs: number, durationMs: number) => void;
  onStatus: (status: EngineStatus) => void;
  onAudioLevel?: (db: number) => void;
  /** The track reached its natural end. */
  onEnded: () => void;
  onError: (message: string) => void;
  onQualityChanged?: () => void;
}

/**
 * One audio backend. The player store owns the queue; an engine only plays one track at a
 * time unless a native crossfade is in progress. `mpv` is the native engine; `html` is the browser audio element, used only when mpv
 * is unavailable.
 */
export interface AudioEngine {
  readonly kind: "mpv" | "html";
  attach(handlers: EngineHandlers): void | Promise<void>;
  readonly crossfade?: {
    seconds: () => number;
    revision: () => number;
    prepare: (track: PlayerTrack) => Promise<number | null>;
    start: (commit: () => boolean) => Promise<boolean>;
    cancel: () => void;
  };
  /** Starts the track, replacing the current one. Rejects with a readable reason. */
  play(track: PlayerTrack, volume: number, timing?: PlayTiming): Promise<void>;
  pause(): Promise<void>;
  resume(): Promise<void>;
  stop(): Promise<void>;
  seek(positionMs: number): Promise<void>;
  setVolume(volume: number): Promise<void>;
  setMuted(muted: boolean): Promise<void>;
}
