import { UNKNOWN_ARTIST } from "@/library/search";
import type { CatalogArtistCredit, CatalogTrack } from "@/types/catalog";

type Track = Pick<CatalogTrack, "artistName" | "artistCredits">;

const mediaType = /^(?:song|track|(?:official |live |lyric |music )*video|(?:official )?audio|single|album|ep|playlist|podcast|episode)$/i;
const durationOrCount = /^(?:(?:\d+:)?\d+:\d{2}|[\d.,]+\s*[kmb]?\s*(?:views|plays|streams))$/i;
const isArtist = (text: string) => !!text && !mediaType.test(text) && !durationOrCount.test(text);

function artistText(text: string) {
  return text.trim().replace(/\s+(?:feat|featuring|ft)\.?\s+/gi, " feat. ").replace(/\s*;\s*/g, " & ");
}

// Provider credits can include a type before the artists and album or view data after them.
export function trackArtistCredits({ artistCredits, artistName }: Track): CatalogArtistCredit[] {
  const credits: CatalogArtistCredit[] = [];
  let separator = " & ";
  let afterArtists = false;
  for (const { text, artistRef } of artistCredits ?? []) {
    for (const part of text.split(/([•·])/)) {
      let value = part.trim();
      if (value === "•" || value === "·") {
        afterArtists = credits.length > 0;
        continue;
      }
      if (!artistRef && credits.length) {
        const join = value.match(/^(?:(feat|featuring|ft)\.?|[&,;]|(?:and|x)$)(?:\s+|$)/i);
        if (join) {
          separator = join[1] ? " feat. " : " & ";
          value = value.slice(join[0].length);
          afterArtists = false;
        }
      }
      if (!isArtist(value) || (afterArtists && !artistRef)) continue;
      if (credits.length) credits.push({ text: separator });
      credits.push({ text: artistText(value), artistRef });
      separator = " & ";
      afterArtists = false;
    }
  }
  if (credits.length > 1) return credits;
  const name = artistName?.split(/[•·]/).map(artistText).find(isArtist);
  if (!credits.length) return [{ text: name || UNKNOWN_ARTIST }];

  // Some providers link only the lead artist and put guests in the plain credit.
  if (name?.startsWith(credits[0].text)) {
    const suffix = name.slice(credits[0].text.length);
    if (/^ (?:feat\.|&) .+/.test(suffix)) credits.push({ text: suffix });
  }
  return credits;
}

export function formatTrackArtists(track: Track): string {
  return trackArtistCredits(track).map((credit) => credit.text).join("");
}
