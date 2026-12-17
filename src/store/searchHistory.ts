import { create } from "zustand";
import { persist } from "zustand/middleware";
import { useSettingsStore } from "./settingsStore";

interface SearchHistory {
  terms: string[];
  record: (term: string) => void;
  remove: (term: string) => void;
  clear: () => void;
}

export const useSearchHistory = create<SearchHistory>()(persist((set) => ({
  terms: [],
  record: (value) => {
    const term = value.trim();
    if (!term || useSettingsStore.getState().privateSession) return;
    set(({ terms }) => ({ terms: [term, ...terms.filter((t) => t.toLowerCase() !== term.toLowerCase())].slice(0, 8) }));
  },
  remove: (term) => set(({ terms }) => ({ terms: terms.filter((t) => t !== term) })),
  clear: () => set({ terms: [] }),
}), { name: "noctane.search-history" }));
