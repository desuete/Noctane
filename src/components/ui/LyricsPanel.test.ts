import { expect, it } from "vitest";
import { parseLyrics } from "./LyricsPanel";

it("orders repeated LRC timestamps in milliseconds and applies the file offset", () => {
  expect(parseLyrics("[ar:Artist]\n[01:00.01][00:01.5]Again\n[00:00.010]Start\n[offset:+50]\n[00:80]bad")).toEqual([
    { time: 0, words: "Start" }, { time: 1450, words: "Again" }, { time: 59960, words: "Again" },
  ]);
});
