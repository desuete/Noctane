import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { expect, it, vi } from "vitest";
import type { PlayerTrack } from "@/playback/types";
import { usePlayerStore, useProgressStore } from "./playerStore";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

it("commits an automatic fade only after native readiness and invalidates obsolete queue entries", async () => {
  const handlers = new Map<string, (event: { event: string; id: number; payload: unknown }) => void>();
  const plays: { id: string; file: string }[] = [];
  const prepared: { id: string; file: string; ready: (generation: number) => void }[] = [];
  let started: ((generation: number | null) => void) | undefined;

  vi.mocked(listen).mockImplementation(async (name, callback) => {
    handlers.set(name, callback);
    return () => {};
  });
  vi.mocked(invoke).mockImplementation((command, data) => {
    if (command === "player_prepare") return Promise.resolve(7);
    if (command === "settings_audio") return Promise.resolve({ crossfadeSeconds: 0, quality: "bestAvailable" });
    if (command === "player_play") {
      const args = data as { playbackRequestId: string; request: { filePath: string } };
      plays.push({ id: args.playbackRequestId, file: args.request.filePath });
      return Promise.resolve(plays.length);
    }
    if (command === "player_stage_next") {
      const args = data as { id: string; request: { filePath: string } };
      return new Promise<{ generation: number; durationMs: number }>((resolve) => {
        const ready = (generation: number) => resolve({ generation, durationMs: 20000 });
        prepared.push({ id: args.id, file: args.request.filePath, ready });
      });
    }
    if (command === "player_start_crossfade") return new Promise<number | null>((resolve) => { started = resolve; });
    if (command === "player_cancel_crossfade") return Promise.resolve(true);
    return Promise.resolve();
  });

  function emit(name: string, payload: unknown) {
    handlers.get(name)?.({ event: name, id: 1, payload });
  }
  function progress(id: string, generation: number, positionMs: number) {
    emit("player://event", { playbackRequestId: id, generation, type: "progress", positionMs, durationMs: 20000 });
  }

  const tracks: PlayerTrack[] = ["one", "remove", "three", "four"].map((id) => ({
    id, title: id, artistName: "", albumTitle: null, artworkSrc: null, durationMs: 20000,
    artistRoute: null, albumRoute: null, source: { kind: "local", filePath: `/${id}.wav` },
  }));
  usePlayerStore.setState({ autoplay: false });
  const player = usePlayerStore.getState();
  player.playQueue(tracks);
  await vi.waitFor(() => expect(plays).toHaveLength(1));
  const outgoing = plays[0].id;
  emit("player://event", { playbackRequestId: outgoing, generation: 1, type: "state", status: "playing" });
  progress(outgoing, 1, 15000);
  expect(prepared).toHaveLength(0);

  emit("settings://audio", { crossfadeSeconds: 3, quality: "bestAvailable" });
  progress(outgoing, 1, 15200);
  expect(prepared[0].file).toBe("/remove.wav");
  player.removeTrack(1);
  expect(invoke).toHaveBeenCalledWith("player_cancel_crossfade", expect.objectContaining({ id: prepared[0].id }));
  prepared[0].ready(14);
  progress(outgoing, 1, 16000);
  expect(prepared[1].file).toBe("/three.wav");
  prepared[1].ready(15);
  progress(outgoing, 1, 17500);
  await vi.waitFor(() => expect(started).toBeDefined());
  expect(usePlayerStore.getState().index).toBe(0);
  emit("player://event", { playbackRequestId: outgoing, generation: 1, type: "ended" });
  progress(prepared[1].id, 15, 150);
  started?.(15);
  await vi.waitFor(() => expect(usePlayerStore.getState().index).toBe(1));
  expect(plays).toHaveLength(1);
  expect(useProgressStore.getState().positionMs).toBe(150);
  progress(outgoing, 1, 19900);
  expect(useProgressStore.getState().positionMs).toBe(150);

  progress(prepared[1].id, 15, 15000);
  expect(prepared[2].file).toBe("/four.wav");
  player.seek(500);
  expect(invoke).toHaveBeenCalledWith("player_cancel_crossfade", expect.objectContaining({ id: prepared[2].id }));
  expect(invoke).toHaveBeenCalledWith("player_seek", { positionMs: 500 });
  prepared[2].ready(16);
  player.next();
  await vi.waitFor(() => expect(plays.map((play) => play.file)).toEqual(["/one.wav", "/four.wav"]));
  player.previous();
  await vi.waitFor(() => expect(plays.map((play) => play.file)).toEqual(["/one.wav", "/four.wav", "/three.wav"]));

  // The new item can end while the WebView is waiting for the cutover acknowledgement.
  started = undefined;
  emit("player://event", { playbackRequestId: plays[2].id, generation: 3, type: "state", status: "playing" });
  progress(plays[2].id, 3, 17600);
  expect(prepared[3].file).toBe("/four.wav");
  prepared[3].ready(17);
  await vi.waitFor(() => expect(started).toBeDefined());
  emit("player://event", { playbackRequestId: prepared[3].id, generation: 17, type: "ended" });
  // Resolve the pending native command without advancing or reloading a second time.
  const complete = started as ((generation: number) => void) | undefined;
  complete?.(17);
  await vi.waitFor(() => expect(usePlayerStore.getState()).toMatchObject({ index: 2, status: "paused" }));
  expect(plays).toHaveLength(3);
});
