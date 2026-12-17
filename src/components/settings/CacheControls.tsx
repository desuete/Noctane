import { Database, Image, Loader2, Music, Save, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/Button";
import type { CacheStatus, ArtworkCacheStatus } from "@/services/cacheApi";
import { formatNumber } from "@/utils/formatNumber";

export const BYTES_PER_GB = 1024 * 1024 * 1024;

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i++;
  }
  const digits = i === 0 ? 0 : value >= 100 ? 0 : value >= 10 ? 1 : 2;
  return `${formatNumber(value, { maximumFractionDigits: digits, useGrouping: false })} ${units[i]}`;
}

export function limitInputFromStatus(status: { unlimited: boolean; limitBytes: number | null; defaultLimitBytes: number }): string {
  const bytes = status.unlimited ? status.defaultLimitBytes : (status.limitBytes ?? status.defaultLimitBytes);
  const gb = bytes / BYTES_PER_GB;
  const rounded = Math.round(gb * 100) / 100;
  return Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(2).replace(/\.?0+$/, "");
}

type CacheProps = (
  | { artwork: true; status: ArtworkCacheStatus | null }
  | { artwork?: false; status: CacheStatus | null }
) & {
  busy: "saveLimit" | "setUnlimited" | "enforce" | "clear" | null;
  loading: boolean;
  limitGb: string;
  unlimited: boolean;
  setLimitGb: (value: string) => void;
  setUnlimited: (value: boolean) => void;
  applyLimit: () => void;
  enforceLimit: () => void;
  clearCache: () => void;
};

export function CacheControls({ artwork, status, busy, loading, limitGb, unlimited, setLimitGb,
  setUnlimited, applyLimit, enforceLimit, clearCache }: CacheProps) {
  const title = artwork ? "Artwork cache" : "Audio cache";
  const Icon = artwork ? Image : Music;
  const limit = status && !status.unlimited ? status.limitBytes ?? status.defaultLimitBytes : null;
  const overLimit = status && limit != null && status.usageBytes > limit;

  return (
    <>
      <div className="settings-heading">
        <Icon aria-hidden="true" />
        <h3>{title}</h3>
        {status && <span className="ml-auto text-xs text-fg-dim">
          {!artwork
            ? `${status.readyTrackCount} ready cached ${status.readyTrackCount === 1 ? "track" : "tracks"}`
            : `${status.readyEntryCount} ${status.readyEntryCount === 1 ? "entry" : "entries"} · ${status.readyBlobCount} ${status.readyBlobCount === 1 ? "blob" : "blobs"}`}
        </span>}
      </div>
      <p className="text-sm text-fg-faint">
        {artwork ? "Saved covers load faster. Clearing them keeps your music and playlists intact."
          : "Streaming doesn’t save new audio files. Clearing the cache skips active and protected files."}
      </p>
      {loading && !status && <p role="status" className="settings-actions mt-3 text-sm text-fg-dim">
        <Loader2 className="h-4 w-4 animate-spin" />{artwork ? "Loading artwork cache status…" : "Loading cache status…"}
      </p>}
      {status && <>
        <div className="settings-actions mt-4 justify-between tabular-nums">
          <span className="font-semibold">{formatBytes(status.usageBytes)} ready
            <span className="font-normal text-fg-dim">{limit == null ? " · Unlimited" : ` of ${formatBytes(limit)}`}</span>
          </span>
          {overLimit && <span className="text-xs text-warning">Over limit</span>}
          {status.diskBytes != null && <span className="text-xs text-fg-dim">On disk {formatBytes(status.diskBytes)}</span>}
        </div>
        {limit != null && limit > 0 &&
          <progress className="settings-usage" aria-label={`${title} usage`} max={limit} value={Math.min(status.usageBytes, limit)} />}
        <div className="settings-actions settings-limits">
          <label className="settings-actions text-sm">Cache limit (GB)
            <input type="number" min="0.1" step="0.1" inputMode="decimal" value={limitGb}
              onChange={(e) => setLimitGb(e.target.value)} disabled={busy !== null || unlimited} className="w-24" />
          </label>
          <label className="settings-actions text-sm text-fg-dim">
            <input type="checkbox" checked={unlimited} disabled={busy !== null} onChange={(e) => setUnlimited(e.target.checked)} />
            Unlimited
          </label>
          <Button variant="primary" disabled={busy !== null} onClick={applyLimit}>
            {busy === "saveLimit" || busy === "setUnlimited" ? <Loader2 className="h-4 w-4 animate-spin" /> : <Save size={16} />}
            Apply limit
          </Button>
        </div>
        <div className="settings-actions">
          <Button disabled={busy !== null} onClick={enforceLimit}>
            {busy === "enforce" ? <Loader2 className="h-4 w-4 animate-spin" /> : <Database size={16} />}
            Enforce limit
          </Button>
          <Button variant="ghost" className="settings-danger ml-auto" disabled={busy !== null} onClick={clearCache}>
            {busy === "clear" ? <Loader2 className="h-4 w-4 animate-spin" /> : <Trash2 size={16} />}
            {artwork ? "Clear artwork cache" : "Clear cache"}
          </Button>
        </div>
      </>}
      {busy && <p role="status" className="mt-3 text-sm text-fg-dim">Working…</p>}
    </>
  );
}
