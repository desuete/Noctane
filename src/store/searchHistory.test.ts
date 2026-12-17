import { expect, it } from "vitest";
import { useSettingsStore } from "./settingsStore";
import { useSearchHistory } from "./searchHistory";

it("keeps unique recent terms and excludes private searches", () => {
  const { record, clear } = useSearchHistory.getState();
  record("Orbit");
  record("moon");
  record(" orbit ");
  useSettingsStore.setState({ privateSession: true });
  record("private");
  expect(useSearchHistory.getState().terms).toEqual(["orbit", "moon"]);
  clear();
  useSettingsStore.setState({ privateSession: false });
});
