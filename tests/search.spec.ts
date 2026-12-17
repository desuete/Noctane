import { expect, test } from "./tauri-mock";

test("Search keeps credits, filters and track actions usable at desktop and compact sizes", async ({ page, tauri }) => {
  await page.addInitScript(() => {
    localStorage.setItem("noctane.search-history", JSON.stringify({ state: { terms: ["Orbit"] }, version: 0 }));
    queueMicrotask(() => {
      const bridge = (window as Window & { __TAURI_INTERNALS__: {
        invoke: (command: string, args?: { query: string }) => Promise<unknown>;
      } }).__TAURI_INTERNALS__;
      const invoke = bridge.invoke;
      bridge.invoke = async (command, args) => {
        if (command === "search_tracks") return [];
        if (command !== "catalog_search") return invoke(command, args);
        const provider = "youtubemusic";
        const track = { provider, playback: { kind: "full" }, durationMs: 0, artworkUrl: null };
        return { stale: false, data: {
          query: args?.query, providers: [], trackCursors: {},
          artists: [{ provider, key: "artist", providerId: "artist", name: "Orbit ".repeat(20) }],
          albums: [{ provider, key: "album", providerId: "album", title: "Orbit", artistName: "Nova" }],
          tracks: [
            { ...track, key: "song", providerId: "song", title: "Orbit ".repeat(30), artistName: "Song • 3:25" },
            { ...track, key: "video", providerId: "video", title: "Live session", artistCredits: [
              { text: "Video • " }, { text: "Nova", artistRef: { provider, id: "artist" } },
            ] },
          ],
        } };
      };
    });
  });
  await page.goto("/");
  await page.getByRole("button", { name: "Search", exact: true }).click();
  await page.getByRole("button", { name: "Orbit", exact: true }).press("Enter");
  await expect(page.getByRole("searchbox")).toBeFocused();
  const tracks = page.getByRole("table", { name: "Catalog tracks" });
  await expect(tracks.getByRole("row")).toHaveCount(2);
  await expect(tracks).toContainText("Song • 3:25");
  await expect(tracks).toContainText("Video • Nova");
  await expect(tracks.getByRole("button", { name: "Nova" })).toBeVisible();

  for (const viewport of [{ width: 1600, height: 1000 }, { width: 960, height: 640 }]) {
    await page.setViewportSize(viewport);
    for (const area of [page.locator(".music-search-body"), tracks]) {
      expect(await area.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
    }
    await expect(tracks.getByRole("button", { name: "Queue actions for Live session" })).toBeInViewport({ ratio: 1 });
  }
  await tracks.getByRole("button", { name: "Queue actions for Live session" }).press("Enter");
  await expect(page.getByRole("dialog")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toBeHidden();

  const filters = page.getByRole("group", { name: "Search filters" });
  for (const name of ["Artists", "Songs", "Albums", "Playlists", "All"]) {
    const filter = filters.getByRole("button", { name, exact: true });
    await filter.click();
    await expect(filter).toHaveAttribute("aria-pressed", "true");
    const expected = name === "Playlists" ? "No matching playlists" : name === "All" ? "Artists" : name;
    await expect(page.getByRole("heading", { name: new RegExp("^" + expected) })).toBeVisible();
  }
  await page.getByRole("button", { name: "Clear search" }).click();
  await expect(page.getByRole("searchbox")).toBeFocused();
  await expect(page.getByRole("heading", { name: "Recent searches" })).toBeVisible();
});
