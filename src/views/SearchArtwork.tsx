import { memo, useMemo, type CSSProperties, type MouseEvent, type PointerEvent } from "react";
import { Artwork } from "@/components/ui/Artwork";
import { matchesText } from "@/library/search";
import { fromCatalog, fromLocal } from "@/playback/sources";
import type { PlayerTrack } from "@/playback/types";
import { useCatalogStore } from "@/store/catalogStore";
import { useLibraryStore } from "@/store/libraryStore";
import { currentTrack, usePlayerStore } from "@/store/playerStore";
import type { CatalogTrack } from "@/types/catalog";
import type { Track } from "@/types/music";
import { formatTrackArtists } from "@/utils/trackArtists";

export function fold(value: string) {
  return value.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();
}

export function matchesSearch(terms: string, ...fields: (string | null)[]) {
  return matchesText(terms, fold(fields.join("\n")));
}

const positions = [
  [30, 20], [235, 75], [430, 10], [640, 80], [830, 15], [980, 90],
  [60, 270], [240, 320], [455, 250], [630, 330], [825, 260], [990, 330],
];

function matchesCover(track: PlayerTrack, terms: string) {
  return matchesSearch(terms, track.title, formatTrackArtists(track), track.albumTitle);
}

function covers(local: Track[], online: CatalogTrack[], limit: number, terms = "") {
  const unique = new Map<string, PlayerTrack>();
  function add(track: PlayerTrack | null) {
    if (!track?.artworkSrc || unique.has(track.artworkSrc) || (terms && !matchesCover(track, terms))) return;
    unique.set(track.artworkSrc, track);
  }
  for (let i = 0; i < Math.max(local.length, online.length) && unique.size < limit; i++) {
    if (local[i]?.artworkPath) add(fromLocal(local[i]));
    if (online[i]?.artworkUrl && unique.size < limit) add(fromCatalog(online[i]));
  }
  return Array.from(unique.values());
}

// Use the prototype's coordinates as ratios of the available content width.
function position(index: number, total: number, searching: boolean) {
  const row = Math.floor(index / 6);
  const count = Math.min(6, total - row * 6);
  const width = searching ? (total < 4 ? 220 : 160) : 130;
  const [x, y] = positions[index];
  const step = width + (searching ? 22 : 52);
  return {
    left: `${!searching && count === 6 ? x / 11 : (550 - width / 2 + (index % 6 - (count - 1) / 2) * step) / 11}%`,
    top: `${(searching ? (total > 6 ? 20 : 90) + row * (width + 60) : y) / 11}cqi`,
    width: `${width / 11}%`,
  };
}

const Cover = memo(Artwork);

export function SearchArtwork({ terms, local, online }: { terms: string; local: Track[]; online?: CatalogTrack[] }) {
  const library = useLibraryStore((s) => s.tracks);
  const home = useCatalogStore((s) => s.home);
  const playing = usePlayerStore((s) => currentTrack(s)?.id);
  const initial = useMemo(() => covers(library, home?.sections.flatMap((section) =>
    section.items.flatMap((item) => item.kind === "track" ? [item.data] : [])) ?? [], positions.length), [library, home]);
  const hits = terms ? initial.filter((track) => matchesCover(track, terms)) : initial;
  const added = terms && !hits.length ? covers(local, online ?? [], 3, terms)
    .filter((track) => !initial.some((cover) => cover.id === track.id)) : [];
  const matches = added.length ? added : hits;
  if (!initial.length && !added.length) return null;
  const rows = Math.ceil(matches.length / 6);
  return (
    <div className="search-sky" data-empty={!rows || undefined} data-searching={!!terms || undefined}>
      <div className="search-orbits" role="group" aria-hidden={!rows || undefined} aria-label={terms ? "Matching covers" : "Explore music"}
        style={{ "--rows": rows } as CSSProperties}>
        {[...initial, ...added].map((track, i) => {
          const index = matches.indexOf(track);
          const label = `${track.title} — ${formatTrackArtists(track)}`;
          return (
            <button type="button" className="search-orb" key={track.id} title={label} aria-label={`Play ${label}`}
              aria-current={playing === track.id || undefined} disabled={index < 0} aria-hidden={index < 0 || undefined}
              data-arriving={i >= initial.length || undefined}
              style={index < 0 ? position(i, initial.length, false) : position(index, matches.length, !!terms)}
              onClick={() => usePlayerStore.getState().playQueue([track], 0)}>
              <div className="search-float" style={{ animationDelay: `${-0.7 * i}s` }}>
                <Cover src={track.artworkSrc} kind="track" className="search-disc" />
              </div>
              <span>{track.title}</span>
            </button>
          );
        })}
      </div>
    </div>
  );
}

const cards = ".search-orb, .search-songs .music-track-row, .media-card-action";

function motionOff() {
  return document.documentElement.hasAttribute("data-reduce-motion") || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
}

export function tilt(event: PointerEvent) {
  if (event.pointerType === "touch" || event.buttons) return;
  const card = (event.target as Element).closest<HTMLElement>(cards);
  if (!card || motionOff()) return;
  const rect = card.getBoundingClientRect();
  const x = (event.clientX - rect.left) / rect.width;
  const y = (event.clientY - rect.top) / rect.height;
  card.style.setProperty("--tilt", `perspective(600px) rotateX(${7 - y * 14}deg) rotateY(${x * 14 - 7}deg)`);
}

export function ripple(event: MouseEvent<HTMLDivElement>) {
  const card = (event.target as Element).closest(cards);
  if (!card || motionOff()) return;
  const ring = event.currentTarget.querySelector<HTMLElement>(".search-ripple")!;
  const bounds = event.currentTarget.getBoundingClientRect();
  const target = card.getBoundingClientRect();
  ring.style.left = `${(event.detail ? event.clientX : target.left + target.width / 2) - bounds.left}px`;
  ring.style.top = `${(event.detail ? event.clientY : target.top + target.height / 2) - bounds.top}px`;
  ring.animate?.([{ transform: "scale(1)", opacity: 1 }, { transform: "scale(5)", opacity: 0 }], { duration: 600, easing: "ease-out" });
}
