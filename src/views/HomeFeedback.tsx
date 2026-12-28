import { Ban, MinusCircle, PlusCircle, ThumbsUp, UserMinus } from "lucide-react";
import { Button } from "@/components/ui/Button";
import { recordingKeys } from "@/playback/recommendations";
import type { Suggestion } from "@/playback/homeRecommendations";
import { artistKey, genreNames, normalize, seedFor, type Taste } from "@/playback/taste";
import type { PlayerTrack } from "@/playback/types";
import { toast } from "@/services/toast";
import { useTasteStore } from "@/store/tasteStore";

export function HomeFeedback({ track, suggestion, close }: {
  track: PlayerTrack; suggestion?: Suggestion; close: () => void;
}) {
  const { profile, save, status } = useTasteStore();
  if (status !== "ready") return null;
  const seed = seedFor(track);
  const artist = artistKey(seed.artist.name);
  const genre = genreNames(track.genre)[0] ?? suggestion?.queryGenre;
  const { preferences, more, fewer, avoid, hidden } = profile;
  const apply = async (patch: Partial<Taste>) => {
    if (await save(patch)) {
      close();
      toast("Recommendations updated", "success");
    }
  };

  return <>
    {suggestion && <p className="text-sm text-fg-dim">{suggestion.reason}</p>}
    <Button variant="ghost" onClick={() => void apply({
      more: [seed, ...more.filter((s) => s.id !== track.id)].slice(0, 40),
      fewer: fewer.filter((name) => name !== artist),
    })}><ThumbsUp size={17} />Show more like this</Button>
    <Button variant="ghost" onClick={() => void apply({
      hidden: [...new Set([...hidden, ...recordingKeys(track)])],
      more: more.filter((s) => s.id !== track.id),
    })}><Ban size={17} />Hide this track</Button>
    {artist && <Button variant="ghost" onClick={() => void apply({ fewer: [...new Set([...fewer, artist])] })}>
      <UserMinus size={17} />Fewer by {seed.artist.name}
    </Button>}
    {genre && <>
      <Button variant="ghost" onClick={() => void apply({
        preferences: { ...preferences, genres: [...new Set([...preferences.genres, genre])],
          focus: [...new Set([...preferences.focus, genre])] },
        avoid: avoid.filter((g) => g !== normalize(genre)),
      })}><PlusCircle size={17} />Explore more {genre}</Button>
      <Button variant="ghost" onClick={() => void apply({
        avoid: [...new Set([...avoid, normalize(genre)])],
        preferences: { ...preferences, genres: preferences.genres.filter((g) => normalize(g) !== normalize(genre)),
          focus: preferences.focus.filter((g) => normalize(g) !== normalize(genre)) },
      })}><MinusCircle size={17} />Less {genre}</Button>
    </>}
  </>;
}
