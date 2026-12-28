import { useEffect, useMemo, useRef, useState } from "react";
import { Check, Plus, Search, X } from "lucide-react";
import { useDebouncedValue } from "@/hooks/useDebouncedValue";
import { genreTracks, searchMusic, tasteSignals } from "@/playback/homeRecommendations";
import { artistKey, emptyTaste, genreNames, normalize, type Preferences, type TasteArtist } from "@/playback/taste";
import { useCatalogStore } from "@/store/catalogStore";
import { useLibraryStore } from "@/store/libraryStore";
import { useTasteStore } from "@/store/tasteStore";
import { toast } from "@/services/toast";
import type { CatalogArtist, CatalogTrack } from "@/types/catalog";
import { PROVIDER_NAMES } from "@/types/catalog";
import { trackArtistCredits } from "@/utils/trackArtists";
import { Artwork } from "@/components/ui/Artwork";
import { Button } from "@/components/ui/Button";
import { Modal } from "@/components/ui/Modal";
import { NoctaneMark } from "@/components/ui/NoctaneMark";
import "./musicTaste.css";

const styles = [
  "Trap", "Hip-hop", "Rap", "R&B", "Alternative R&B", "Cloud Rap", "Rage", "Underground Rap", "Drill", "Phonk",
  "Electronic", "House", "Techno", "Hyperpop", "Pop", "Indie", "Rock", "Metal", "Jazz", "Soul", "Ambient",
  "Experimental", "Classical", "Folk", "Country", "Reggae", "Afrobeats", "Reggaeton", "K-pop", "Blues",
  "Punk", "Drum and Bass", "Shoegaze", "Disco", "Funk", "Gospel", "Dancehall", "Latin", "J-pop", "Lo-fi",
];
const toggle = (list: string[], name: string) => list.includes(name) ? list.filter((g) => g !== name) : [...list, name];

function Choices({ options, selected, change }: { options: string[]; selected: string[]; change: (values: string[]) => void }) {
  return <div className="taste-choices">
    {options.map((name) => {
      const active = selected.includes(name);
      const Icon = active ? Check : Plus;
      return <button key={name} type="button" aria-pressed={active} onClick={() => change(toggle(selected, name))}>
        <Icon size={15} aria-hidden="true" />{name}
      </button>;
    })}
  </div>;
}

function Filter({ label, value, change }: { label: string; value: string; change: (value: string) => void }) {
  return <label className="taste-search">
    <Search size={17} aria-hidden="true" />
    <input className="app-input" type="search" aria-label={label} placeholder={label} autoComplete="off"
      value={value} onChange={(e) => change(e.target.value)} />
  </label>;
}

type EditorProps = { draft: Preferences; update: (patch: Partial<Preferences>) => void };

function Genres({ draft, update }: EditorProps) {
  const [query, setQuery] = useState("");
  const tracks = useLibraryStore((s) => s.tracks);
  const home = useCatalogStore((s) => s.home);
  const options = useMemo(() => {
    const all = new Map<string, string>();
    const add = (name: string) => all.set(normalize(name), name);
    for (const track of tracks) genreNames(track.genre).forEach(add);
    for (const item of home?.sections.flatMap((s) => s.items) ?? []) {
      if (item.kind === "track") genreNames(item.data.genre).forEach(add);
    }
    [...styles, ...draft.genres].forEach(add);
    return [...all.values()];
  }, [tracks, home, draft.genres]);
  const matches = options.filter((g) => normalize(g).includes(normalize(query)));
  return <>
    <Filter label="Search genres" value={query} change={setQuery} />
    <Choices options={matches} selected={draft.genres}
      change={(genres) => update({ genres, focus: draft.focus.filter((g) => genres.includes(g)) })} />
    {!matches.length && <p role="status">No matching genres. Try another spelling or search for an artist in the next step.</p>}
  </>;
}

type ArtistOption = TasteArtist & { detail: string; path?: string | null };

function optionsFor(artists: CatalogArtist[], tracks: CatalogTrack[]): ArtistOption[] {
  const choices: ArtistOption[] = artists.map((a) => ({
    name: a.name, image: a.imageUrl, ref: { provider: a.provider, id: a.providerId },
    detail: a.followers != null ? `${a.followers.toLocaleString()} followers`
      : a.albumCount != null ? `${a.albumCount} albums` : PROVIDER_NAMES[a.provider],
  }));
  for (const track of tracks) {
    const lead = trackArtistCredits(track)[0];
    const ref = lead.artistRef ?? track.artistRef;
    if (ref) choices.push({ name: lead.text, ref, detail: track.title });
  }
  return choices;
}

function Artists({ draft, update }: EditorProps) {
  const [query, setQuery] = useState("");
  const search = useDebouncedValue(query.trim(), 300);
  const library = useLibraryStore((s) => s.artists);
  const home = useCatalogStore((s) => s.home);
  const disabled = useCatalogStore((s) => s.error?.includes("is turned off in Settings"));
  const [results, setResults] = useState<ArtistOption[]>([]);
  const [pending, setPending] = useState(false);
  const [failed, setFailed] = useState(false);
  const { artists, genres } = draft;

  useEffect(() => {
    setResults([]);
    setFailed(false);
    setPending(false);
    if (disabled) return;
    const queries = search ? [search] : genres.slice(0, 2).map((g) => g + " music");
    if (!queries.length) return;
    let active = true;
    setPending(true);
    void Promise.allSettled(queries.map(searchMusic)).then((responses) => {
      if (!active) return;
      const groups = responses.map((r) => {
        if (r.status !== "fulfilled") return [];
        const { artists, tracks } = r.value;
        if (search) return optionsFor(artists, tracks);
        const credits = optionsFor([], genreTracks(tracks));
        const names = new Set(credits.map((a) => artistKey(a.name)));
        return [...optionsFor(artists.filter((a) => names.has(artistKey(a.name))), []), ...credits];
      });
      const suggestions: ArtistOption[] = [];
      for (let i = 0; groups.some((group) => group[i]); i++) {
        for (const group of groups) if (group[i]) suggestions.push(group[i]);
      }
      setResults(suggestions);
      setFailed(responses.every((r) => r.status === "rejected"));
      setPending(false);
    });
    return () => { active = false; };
  }, [search, genres, disabled]);

  const options = useMemo(() => {
    const items = home?.sections.flatMap((s) => s.items) ?? [];
    const feed = optionsFor(items.flatMap((i) => i.kind === "artist" ? [i.data] : [])
      .sort((a, b) => (b.followers ?? 0) - (a.followers ?? 0)),
      items.flatMap((i) => i.kind === "track" ? [i.data] : []));
    const local: ArtistOption[] = library.map((a) => ({ name: a.name, path: a.imagePath, detail: `${a.trackCount} tracks in your library` }));
    const unique = new Map<string, ArtistOption>();
    const ids = new Set<string>();
    const term = normalize(query);
    for (const option of [...results, ...feed, ...local]) {
      const key = artistKey(option.name);
      const id = option.ref && option.ref.provider + ":" + option.ref.id;
      if (!key || !key.includes(term) || unique.has(key) || (id && ids.has(id))) continue;
      unique.set(key, option);
      if (id) ids.add(id);
    }
    return [...unique.values()].sort((a, b) => Number(normalize(b.name) === term) - Number(normalize(a.name) === term)
      || normalize(a.name).indexOf(term) - normalize(b.name).indexOf(term))
      .slice(0, term ? 24 : 8);
  }, [home, library, results, query]);

  const remove = (name: string) => update({ artists: artists.filter((a) => artistKey(a.name) !== artistKey(name)) });
  return <>
    <Filter label="Search artists" value={query} change={setQuery} />
    {!!artists.length && <div className="taste-choices" aria-label="Favorite artists">
      {artists.map(({ name }) => <button type="button" key={name} aria-label={`Remove ${name}`} onClick={() => remove(name)}>
        {name}<X size={14} aria-hidden="true" />
      </button>)}
    </div>}
    <p role="status">{pending || query.trim() !== search ? "Finding artists…" : failed || disabled
      ? "Online search is unavailable. You can choose from saved results or continue."
      : query ? options.length ? "Matching artists" : "No artist found. Try a different name."
        : options.length ? "Artists to start with" : "Search for a favorite artist or continue."}</p>
    <div className="taste-artists">
      {options.map(({ name, image, path, detail, ref }) => {
        const active = artists.some((a) => artistKey(a.name) === artistKey(name));
        const Icon = active ? Check : Plus;
        return <button key={name} type="button" aria-pressed={active} onClick={() => {
          if (active) remove(name);
          else update({ artists: [...artists, { name, image, ref }] });
        }}>
          <Artwork kind="artist" src={image} path={path} className="taste-photo" />
          <span><strong>{name}</strong><small>{detail}</small></span><Icon size={17} aria-hidden="true" />
        </button>;
      })}
    </div>
  </>;
}

const controls = [
  ["discovery", "Artists", "Familiar", "New to me"],
  ["reach", "Scene", "Mainstream", "Underground"],
  ["sound", "Sound", "Melodic", "Aggressive"],
  ["era", "Releases", "Older", "Recent"],
] as const;

function Refine({ draft, update }: EditorProps) {
  return <>
    {controls.map(([key, title, low, high]) => <div key={key} className="taste-direction" role="group" aria-label={title}>
      <strong>{title}</strong>
      {[low, "Balanced", high].map((label, index) => <button type="button" key={label} aria-pressed={draft[key] === index - 1}
        onClick={() => update({ [key]: index - 1 })}>{label}</button>)}
    </div>)}
    <p>Scene and sound guide genre searches. Release preferences apply when dates are available.</p>
    {!!draft.genres.length && <>
      <strong>Which genres should come up more often?</strong>
      <Choices options={draft.genres} selected={draft.focus} change={(focus) => update({ focus })} />
    </>}
  </>;
}

function Review({ draft }: Pick<EditorProps, "draft">) {
  const directions = controls.flatMap(([key, , low, high]) => draft[key] ? [draft[key] < 0 ? low : high] : []);
  return <dl className="taste-review">
    <dt>Genres</dt><dd>{draft.genres.join(", ") || "No preference"}</dd>
    <dt>Favorite artists</dt><dd>{draft.artists.map((a) => a.name).join(", ") || "No preference"}</dd>
    <dt>Discovery</dt><dd>{directions.join(", ") || "Balanced"}</dd>
    {!!draft.focus.length && <><dt>More often</dt><dd>{draft.focus.join(", ")}</dd></>}
  </dl>;
}

const steps = [
  ["Genres", "What do you listen to?", Genres],
  ["Artists", "Who’s on repeat?", Artists],
  ["Discovery", "Fine-tune your mix", Refine],
  ["Review", "Your music taste", Review],
] as const;

export function TasteEditor({ onboarding = false, onClose }: { onboarding?: boolean; onClose: () => void }) {
  const [step, setStep] = useState(0);
  const [draft, setDraft] = useState(() => useTasteStore.getState().profile.preferences);
  const [saving, setSaving] = useState(false);
  const [dialog, reopen] = useState(0);
  const heading = useRef<HTMLHeadingElement>(null);
  const [, title, Content] = steps[step];
  useEffect(() => { heading.current?.focus(); }, [step]);
  async function finish(skip = false) {
    if (saving) return;
    setSaving(true);
    const { save, profile } = useTasteStore.getState();
    const saved = await save(skip ? {} : {
      preferences: draft,
      fewer: profile.fewer.filter((key) => profile.preferences.artists.some((a) => artistKey(a.name) === key)
        || !draft.artists.some((a) => artistKey(a.name) === key)),
      avoid: profile.avoid.filter((key) => !draft.genres.some((name) => normalize(name) === key)),
    });
    if (saved) onClose();
    else setSaving(false);
  }
  return <Modal key={dialog} label="Music taste" className="taste-dialog" onClose={() => {
    if (!onboarding) return onClose();
    // Keep unsaved choices if a native dialog dismissal cannot be persisted.
    reopen(dialog + 1);
    void finish(true);
  }}>
    {(dismiss) => <div className="taste-editor">
      <header>
        <NoctaneMark className="w-9" />
        <ol>{steps.map(([name], n) => <li key={name} aria-current={step === n ? "step" : undefined}>
          <button type="button" aria-label={`Go to ${name}`} disabled={saving || (onboarding && n > step)} onClick={() => setStep(n)}>{name}</button>
        </li>)}</ol>
      </header>
      <h2 tabIndex={-1} ref={heading}>{title}</h2>
      <div className="taste-body" key={step}>
        <Content draft={draft} update={(patch) => setDraft({ ...draft, ...patch })} />
      </div>
      {onboarding && <p>If you skip, your first picks will be less personal. You can set this up later in Settings.</p>}
      <footer>
        <Button variant="ghost" disabled={saving} onClick={() => onboarding ? void finish(true) : dismiss()}>
          {onboarding ? "Skip setup" : "Cancel"}
        </Button>
        {step > 0 && <Button disabled={saving} onClick={() => setStep(step - 1)}>Back</Button>}
        {step < 3 && <Button variant="primary" disabled={saving} onClick={() => setStep(step + 1)}>
          {step === 2 ? "Review" : "Next"}
        </Button>}
        {(!onboarding || step === 3) && <Button variant={step === 3 ? "primary" : "secondary"} disabled={saving}
          onClick={() => void finish()}>{saving ? "Saving…" : onboarding ? "Finish" : "Save changes"}</Button>}
      </footer>
    </div>}
  </Modal>;
}

export function MusicTaste() {
  const [editing, setEditing] = useState(false);
  const { profile, save, status, open, owner } = useTasteStore();
  const learned = useMemo(() => tasteSignals({ ...emptyTaste(), activity: profile.activity }, []), [profile.activity]);
  const summary = [...learned.favoriteArtists.slice(0, 4), ...learned.favoriteGenres.slice(0, 4)].map((s) => s.name);
  return <section className="settings-card">
    <h3>Music taste</h3>
    {status === "error" ? <Button onClick={() => void open(owner)}>Retry loading music taste</Button> : <>
      <Review draft={profile.preferences} />
      <div className="settings-row">
        <div className="settings-label">From your listening
          <p className="settings-detail">{summary.join(", ") || "Play or queue music to build a listening profile."}</p>
        </div>
        <Button disabled={status !== "ready"} onClick={() => setEditing(true)}>Edit music taste</Button>
      </div>
      <div className="settings-row">
        <div className="settings-label">Recommendations on this device
          <p className="settings-detail">Reset preferences, feedback and learned patterns. Your history and liked songs stay in your library.</p>
        </div>
        <Button className="settings-danger" variant="ghost" disabled={status !== "ready"} onClick={async () => {
          try {
            // Tauri replaces window.confirm with an asynchronous native dialog.
            if (!await window.confirm("Reset your music taste, recommendation feedback and learned patterns?")) return;
            if (owner === useTasteStore.getState().owner && await save(emptyTaste())) toast("Recommendations reset", "success");
          } catch {
            toast("Could not confirm the reset.", "error");
          }
        }}>Reset recommendations</Button>
      </div>
      {editing && <TasteEditor onClose={() => setEditing(false)} />}
    </>}
  </section>;
}
