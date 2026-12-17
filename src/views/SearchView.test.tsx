import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useLibraryStore } from "@/store/libraryStore";
import { useNavigationStore } from "@/store/navigationStore";
import { useScopeStore } from "@/store/scopeStore";
import { useSearchHistory } from "@/store/searchHistory";
import { usePlayerStore } from "@/store/playerStore";
import { libraryApi } from "@/services/libraryApi";
import type { Track } from "@/types/music";
import type { CatalogArtist, SearchResults } from "@/types/catalog";
import { SearchView } from "./SearchView";
import { useOnlineSearch } from "./online/useOnlineSearch";

vi.mock("./online/useOnlineSearch", () => ({ useOnlineSearch: vi.fn() }));
vi.mock("@/services/libraryApi", () => ({ libraryApi: { searchTracks: vi.fn(async () => []) } }));
vi.mock("@/services/perfApi", () => ({ artworkLogWrite: vi.fn(), perfLogEvent: vi.fn() }));

const artist: CatalogArtist = {
  key: "youtubemusic:artist",
  provider: "youtubemusic",
  providerId: "artist",
  name: "Catalog artist",
  imageUrl: null,
  externalUrl: null,
  followers: null,
  albumCount: null,
  playback: "full",
};

function emptyResults(query: string): SearchResults {
  return { query, artists: [], albums: [], tracks: [], providers: [], trackCursors: {} };
}

const reload = vi.fn();
function searchState(overrides: Partial<ReturnType<typeof useOnlineSearch>>) {
  vi.mocked(useOnlineSearch).mockReturnValue({ query: "rotation", data: null, error: null, stale: false, loading: false, reload, ...overrides });
}

afterEach(cleanup);
beforeEach(() => {
  useNavigationStore.setState({ ...useNavigationStore.getInitialState(), query: "rotation" });
  useLibraryStore.setState(useLibraryStore.getInitialState());
  useScopeStore.setState({ scope: "local" });
  useSearchHistory.setState({ terms: [] });
  reload.mockClear();
});

describe("Phase 2 Search", () => {
  it("keeps keyboard focus useful when selecting, removing and clearing recent searches", () => {
    useNavigationStore.setState({ query: "" });
    useSearchHistory.setState({ terms: ["first", "second", "third"] });
    searchState({ data: emptyResults("second") });
    render(<SearchView />);
    const input = screen.getByRole("searchbox");
    const button = (name: string) => screen.getByRole("button", { name });

    fireEvent.click(button("Remove first"));
    expect(button("Remove second")).toHaveFocus();
    expect(screen.queryByText("first")).not.toBeInTheDocument();
    fireEvent.click(button("second"));
    expect(input).toHaveValue("second");
    expect(input).toHaveFocus();
    fireEvent.keyDown(input, { key: "Escape" });
    fireEvent.click(button("Clear all"));
    expect(input).toHaveFocus();
    expect(screen.getByRole("status")).toHaveTextContent("Search your library");
    expect(useSearchHistory.getState().terms).toEqual([]);
  });

  it("keeps outdated results hidden while allowing the new search to be retried", () => {
    searchState({ query: "previous", data: { ...emptyResults("previous"), artists: [artist] } });
    const view = render(<SearchView />);
    expect(screen.getByRole("searchbox", { name: "Search music" })).toHaveValue("rotation");
    expect(screen.getByRole("status")).toHaveTextContent("Searching");
    expect(screen.queryByText(artist.name)).not.toBeInTheDocument();

    searchState({ error: "Provider timed out" });
    view.rerender(<SearchView />);
    expect(screen.getByRole("heading", { name: "Search failed" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(reload).toHaveBeenCalledOnce();
  });

  it("opens the existing online Artists destination with the current query", () => {
    const artists = Array.from({ length: 4 }, (_, i) => ({ ...artist, key: `${i}`, providerId: `${i}`, name: `Artist ${i}` }));
    searchState({ data: { ...emptyResults("rotation"), artists } });
    render(<SearchView />);
    expect(screen.getAllByRole("button", { name: /^Artist \d$/ })).toHaveLength(3);
    expect(screen.getByRole("heading", { name: /^Artists\s*4$/ })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "See all artists" }));
    const { history, index, query } = useNavigationStore.getState();
    expect(history[index]).toEqual({ page: "artists" });
    expect(query).toBe("rotation");
    expect(useScopeStore.getState().scope).toBe("online");
  });

  it("plays only the clicked local result and clears the query", async () => {
    const track: Track = {
      id: 1, title: "Rotation", filePath: "/music/rotation.mp3", source: "local", sourceRef: "/music/rotation.mp3",
      artistId: null, artistName: null, albumId: null, albumTitle: null, trackNumber: null, discNumber: null,
      durationMs: 120000, year: null, genre: null, artworkPath: null, addedAt: 0, liked: false,
    };
    vi.mocked(libraryApi.searchTracks).mockResolvedValueOnce([track, { ...track, id: 2, title: "Rotation II" }]);
    searchState({ data: emptyResults("rotation") });
    const originalPlayQueue = usePlayerStore.getState().playQueue;
    const playQueue = vi.fn();
    usePlayerStore.setState({ playQueue });
    try {
      render(<SearchView />);
      fireEvent.click(await screen.findByRole("button", { name: "Rotation" }));
      expect(playQueue).toHaveBeenCalledWith([expect.objectContaining({ id: "local:1" })], 0);
      fireEvent.click(screen.getByRole("button", { name: "Clear search" }));
      expect(screen.getByRole("searchbox", { name: "Search music" })).toHaveFocus();
      expect(useNavigationStore.getState().query).toBe("");
    } finally {
      usePlayerStore.setState({ playQueue: originalPlayQueue });
    }
  });

  it("finds matching local playlists even when there are no online matches", () => {
    searchState({ data: emptyResults("rotation") });
    useLibraryStore.setState({ playlists: [{
      id: 8, name: "Evening rotation", createdAt: 0, updatedAt: 0, trackCount: 0, durationMs: 0, artworkPath: null,
    }] });
    render(<SearchView />);
    const heading = screen.getByRole("heading", { name: /Playlists in your library/ });
    const section = heading.closest("section")!;
    fireEvent.click(within(section).getByRole("button", { name: "Evening rotation" }));
    const { history, index } = useNavigationStore.getState();
    expect(history[index]).toEqual({ page: "playlist", id: 8 });
  });
});
