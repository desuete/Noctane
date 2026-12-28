import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { errorMessage } from "@/services/libraryApi";
import { perfLogEvent } from "@/services/perfApi";
import { playTiming, type PlayTiming, type AudioEngine, type EngineHandlers, type EngineStatus } from "./engine";
import { settingsApi, type AudioPreferences, type AudioQuality } from "@/services/settingsApi";
import type { PlayerTrack } from "./types";

/** Mirrors `PlayerEvent` in src-tauri/src/player/engine.rs. */
type PlayerEvent = { playbackRequestId: string | null; generation: number } & (
  | { type: "progress"; positionMs: number; durationMs: number }
  | { type: "state"; status: EngineStatus }
  | { type: "audioClock" }
  | { type: "audioLevel"; db: number }
  | { type: "ended" }
  | { type: "error"; message: string }
);

type Playback = {
  playbackRequestId: string;
  provider: string | null;
  videoId: string | null;
  generation: number | null;
  loggedProgress: boolean;
  loggedPlaying: boolean;
  timing?: PlayTiming;
};

type Staged = {
  from: Playback;
  play: Playback;
  outgoingEnded: boolean;
  progress?: Extract<PlayerEvent, { type: "progress" }>;
  state?: Extract<PlayerEvent, { type: "state" }>;
  terminal?: Extract<PlayerEvent, { type: "ended" | "error" }>;
  cancellation?: Promise<boolean>;
};

function toRequest(track: PlayerTrack) {
  return track.source.kind === "local"
    ? { kind: "local", filePath: track.source.filePath }
    : { kind: "catalog", provider: track.source.provider, providerId: track.source.providerId };
}

function newPlayback(track: PlayerTrack): Playback {
  const request = toRequest(track);
  return {
    playbackRequestId: crypto.randomUUID(),
    provider: request.provider ?? null,
    videoId: request.provider === "youtubemusic" ? request.providerId : null,
    generation: null,
    loggedProgress: false,
    loggedPlaying: false,
  };
}

/**
 * The native engine: mpv, controlled by the Rust backend. The backend resolves provider
 * streams itself, so this only says *what* to play. Events carry a generation so anything
 * from a track that has since been replaced is ignored.
 */
export class MpvEngine implements AudioEngine {
  readonly kind = "mpv" as const;
  private handlers: EngineHandlers | null = null;
  private listening = false;
  private sequence = 0;
  private playback: Playback | null = null;
  private staged: Staged | null = null;
  private fadeSeconds = 0;
  private fadeRevision = 0;
  private switching: Staged | null = null;

  readonly crossfade = {
    seconds: () => this.fadeSeconds,
    revision: () => this.fadeRevision,
    prepare: (track: PlayerTrack) => this.prepareNext(track),
    start: (commit: () => boolean) => this.startCrossfade(commit),
    cancel: () => this.cancelCrossfade(),
  };

  constructor(private readonly clientId: number) {}

  private nextSelection() {
    return { clientId: this.clientId, sequence: ++this.sequence };
  }

  async attach(handlers: EngineHandlers): Promise<void> {
    this.handlers = handlers;
    if (this.listening) return;
    this.listening = true;
    await listen<PlayerEvent>("player://event", (e) => this.onEvent(e.payload));
    let received = false;
    let quality: AudioQuality | undefined;
    void listen<AudioPreferences>("settings://audio", ({ payload }) => {
      received = true;
      this.fadeSeconds = payload.crossfadeSeconds;
      this.fadeRevision++;
      this.cancelCrossfade();
      if (payload.quality !== quality) this.handlers?.onQualityChanged?.();
      quality = payload.quality;
    }).then(() => settingsApi.audio()).then((value) => {
      if (!received && value) {
        this.fadeSeconds = value.crossfadeSeconds;
        quality = value.quality;
      }
    }).catch((error) => console.warn("Could not read crossfade preferences:", errorMessage(error)));
  }

  private onEvent(event: PlayerEvent) {
    const h = this.handlers;
    const play = this.playback;
    const switching = this.switching;
    if (switching && event.playbackRequestId === switching.play.playbackRequestId) {
      if (event.type === "progress") switching.progress = event;
      else if (event.type === "state") switching.state = event;
      else if (event.type === "ended" || event.type === "error") switching.terminal = event;
      return;
    }
    if (!h || !play || event.playbackRequestId !== play.playbackRequestId) return;
    if (switching?.from === play && event.type === "ended") {
      switching.outgoingEnded = true;
      return;
    }
    if (play.generation !== null && event.generation !== play.generation) return;
    switch (event.type) {
      case "audioLevel":
        if (Number.isFinite(event.db)) h.onAudioLevel?.(event.db);
        break;
      case "audioClock": {
        const now = performance.now();
        if (play.timing) {
          const { actionAt, clickAt } = play.timing;
          perfLogEvent(play.playbackRequestId, play.provider, "playback.first_audio_clock", JSON.stringify({
            generation: event.generation,
            action_to_clock_ms: now - actionAt,
            click_to_clock_ms: clickAt !== undefined ? now - clickAt : undefined,
          }));
        }
        break;
      }
      case "progress": {
        if (!play.loggedProgress) {
          play.loggedProgress = true;
          perfLogEvent(
            play.playbackRequestId,
            play.provider,
            "playback.mpv_first_progress",
            `generation=${event.generation} position_ms=${event.positionMs} duration_ms=${event.durationMs}${play.videoId ? ` video_id=${play.videoId}` : ""} playback_id=${play.playbackRequestId}`,
          );
        }
        h.onProgress(event.positionMs, event.durationMs);
        break;
      }
      case "state": {
        const received = performance.now();
        h.onStatus(event.status);
        if (event.status === "playing" && !play.loggedPlaying) {
          play.loggedPlaying = true;
          const timing = play.timing;
          perfLogEvent(
            play.playbackRequestId,
            play.provider,
            "playback.mpv_first_playing",
            JSON.stringify({
              generation: event.generation,
              action_to_playing_ms: timing && received - timing.actionAt,
              click_to_playing_ms: timing?.clickAt !== undefined ? received - timing.clickAt : undefined,
            }),
          );
        }
        break;
      }
      case "ended":
        this.playback = null;
        h.onEnded();
        break;
      case "error":
        this.playback = null;
        h.onError(event.message);
        break;
    }
  }

  async play(track: PlayerTrack, volume: number, timing = playTiming()): Promise<void> {
    this.cancelCrossfade();
    const play = newPlayback(track);
    const { playbackRequestId, videoId } = play;
    play.timing = timing;
    this.playback = play;
    try {
      const request = toRequest(track);
      const dispatchMs = performance.now() - timing.actionAt;
      const started = invoke<number>("player_play", {
        request,
        volume,
        playbackRequestId,
        clientToCommandDispatchMs: Math.round(dispatchMs),
        selectionOrder: this.nextSelection(),
      });
      perfLogEvent(playbackRequestId, play.provider, "playback.dispatch", JSON.stringify({
        click_to_action_ms: timing.clickAt !== undefined ? timing.actionAt - timing.clickAt : undefined,
        action_to_invoke_ms: dispatchMs,
      }));
      const generation = await started;
      if (this.playback !== play) return;
      play.generation = generation;
      perfLogEvent(
        playbackRequestId,
        track.source.kind === "catalog" ? track.source.provider : null,
        "playback.command_returned",
        `playback_id=${playbackRequestId} generation=${generation}${videoId ? ` video_id=${videoId}` : ""}`,
      );
    } catch (error) {
      if (this.playback === play) this.playback = null;
      throw error;
    }
  }

  private async prepareNext(track: PlayerTrack): Promise<number | null> {
    const from = this.playback;
    if (!from || !this.fadeSeconds) return null;
    this.cancelCrossfade();
    const play = newPlayback(track);
    const stage: Staged = { from, play, outgoingEnded: false };
    this.staged = stage;
    try {
      const ready = await invoke<{ generation: number; durationMs: number } | null>("player_stage_next", {
        request: toRequest(track),
        id: play.playbackRequestId,
        from: from.playbackRequestId,
        order: this.nextSelection(),
      });
      if (this.staged !== stage || !ready) return null;
      play.generation = ready.generation;
      return ready.durationMs;
    } catch (error) {
      console.warn("Could not prepare the crossfade:", errorMessage(error));
      return null;
    }
  }

  private cancelCrossfade() {
    const stage = this.staged;
    if (!stage) return;
    this.staged = null;
    stage.cancellation = invoke<boolean>("player_cancel_crossfade", {
      id: stage.play.playbackRequestId,
      order: this.nextSelection(),
    }).catch((error) => {
      console.warn("Could not cancel the crossfade:", errorMessage(error));
      return false;
    });
  }

  private async startCrossfade(commit: () => boolean): Promise<boolean> {
    const stage = this.staged;
    if (!stage || this.switching || stage.play.generation === null) return false;
    this.switching = stage;
    try {
      const generation = await invoke<number | null>("player_start_crossfade", {
        id: stage.play.playbackRequestId,
        order: this.nextSelection(),
      });
      if (this.playback !== stage.from || generation === null) return false;
      if (this.staged !== stage || !commit()) {
        if (this.staged === stage) this.cancelCrossfade();
        const restored = await stage.cancellation;
        if (!restored && this.playback === stage.from) stage.outgoingEnded = true;
        return false;
      }
      this.staged = null;
      stage.play.generation = generation;
      this.playback = stage.play;
      this.switching = null;
      if (stage.progress) this.onEvent(stage.progress);
      if (stage.state) this.onEvent(stage.state);
      else this.handlers?.onStatus("playing");
      if (stage.terminal) this.onEvent(stage.terminal);
      return true;
    } catch (error) {
      console.warn("Could not start the crossfade:", errorMessage(error));
      return false;
    } finally {
      if (this.switching === stage) this.switching = null;
      if (stage.outgoingEnded && this.playback === stage.from) this.handlers?.onEnded();
    }
  }

  private call(command: string, args?: Record<string, unknown>): Promise<void> {
    return invoke<void>(command, args).catch((e) => {
      throw new Error(errorMessage(e));
    });
  }

  pause = () => this.call("player_pause");
  resume = () => this.call("player_resume");
  stop = () => {
    this.cancelCrossfade();
    this.playback = null;
    return this.call("player_stop", { selectionOrder: this.nextSelection() });
  };
  seek = (positionMs: number) => {
    this.cancelCrossfade();
    return this.call("player_seek", { positionMs: Math.max(0, Math.round(positionMs)) });
  };
  setVolume = (volume: number) => this.call("player_set_volume", { volume });
  setMuted = (muted: boolean) => this.call("player_set_muted", { muted });
}

/** Prepares the native backend and gets a new playback client ID after a WebView reload. */
export async function prepareMpv(): Promise<MpvEngine | null> {
  try {
    const clientId = await invoke<number | null>("player_prepare");
    return clientId == null ? null : new MpvEngine(clientId);
  } catch (error) {
    console.warn("Could not prepare mpv:", errorMessage(error));
    return null;
  }
}
