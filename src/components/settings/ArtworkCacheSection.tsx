import { useCallback, useEffect, useState } from "react";
import { artworkCacheApi, type ArtworkCacheStatus, type EnforceArtworkCacheLimitResult, type ClearCacheResult } from "@/services/cacheApi";
import { errorMessage } from "@/services/libraryApi";
import { BYTES_PER_GB, CacheControls, formatBytes, limitInputFromStatus } from "@/components/settings/CacheControls";
import { cn } from "@/utils/cn";

export function ArtworkCacheSection() {
  const [status, setStatus] = useState<ArtworkCacheStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<null | "saveLimit" | "setUnlimited" | "enforce" | "clear">(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ ok: boolean; text: string } | null>(null);
  const [limitGb, setLimitGb] = useState("2");
  const [unlimited, setUnlimited] = useState(false);

  const syncForm = useCallback((s: ArtworkCacheStatus) => {
    setStatus(s);
    setUnlimited(s.unlimited);
    setLimitGb(limitInputFromStatus(s));
  }, []);

  const loadStatus = useCallback(async (initial = false) => {
    if (initial) setLoading(true);
    try {
      const s = await artworkCacheApi.getStatus();
      syncForm(s);
      setError(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      if (initial) setLoading(false);
    }
  }, [syncForm]);

  useEffect(() => {
    void loadStatus(true);
  }, [loadStatus]);

  const run = async <T,>(
    action: "saveLimit" | "setUnlimited" | "enforce" | "clear",
    job: () => Promise<T>,
    onSuccess: (result: T) => Promise<void> | void,
  ) => {
    if (busy) return;
    setBusy(action);
    setNotice(null);
    try {
      const result = await job();
      await onSuccess(result);
      setError(null);
    } catch (e) {
      setNotice({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(null);
    }
  };

  const applyLimit = async () => {
    if (busy) return;
    if (unlimited) {
      await run("setUnlimited", () => artworkCacheApi.setUnlimited(), async () => {
        const refreshed = await artworkCacheApi.getStatus();
        syncForm(refreshed);
        setNotice({ ok: true, text: "Artwork cache set to Unlimited. Size-based eviction is disabled." });
      });
      return;
    }
    const gb = Number(limitGb);
    if (!Number.isSafeInteger(Math.round(gb * BYTES_PER_GB)) || gb <= 0) {
      setNotice({ ok: false, text: "Enter a finite cache limit greater than 0 GB, or enable Unlimited." });
      return;
    }
    const bytes = Math.max(1, Math.round(gb * BYTES_PER_GB));
    await run("saveLimit", () => artworkCacheApi.setLimit(bytes), async () => {
      let enforced;
      try {
        enforced = await artworkCacheApi.enforceLimit();
      } catch (error) {
        syncForm((await artworkCacheApi.getStatus()));
        setNotice({ ok: false, text: `Limit saved. Enforcement failed: ${errorMessage(error)}` });
        return;
      }
      syncForm(await artworkCacheApi.getStatus());
      if (enforced.limitBytes != null && enforced.usageBytesAfter > enforced.limitBytes) {
        setNotice({ ok: false, text: "Limit saved. Some cache entries remain above the limit because they could not be evicted." });
      } else if (enforced.entriesEvicted > 0) {
        setNotice({ ok: true, text: `Artwork cache limit set to ${formatBytes(bytes)}. Evicted ${enforced.entriesEvicted} eligible entr${enforced.entriesEvicted === 1 ? "y" : "ies"} (${formatBytes(enforced.bytesFreed)} freed).` });
      } else {
        setNotice({ ok: true, text: `Artwork cache limit set to ${formatBytes(bytes)}.` });
      }
    });
  };

  const enforceLimit = async () => {
    if (busy) return;
    await run("enforce", () => artworkCacheApi.enforceLimit(), async (result: EnforceArtworkCacheLimitResult) => {
      const refreshed = await artworkCacheApi.getStatus();
      syncForm(refreshed);
      if (result.unlimited) {
        setNotice({ ok: true, text: "Unlimited mode: size-based eviction is disabled." });
      } else if (result.limitBytes != null && result.usageBytesAfter > result.limitBytes) {
        setNotice({ ok: false, text: "Cache is still above the limit. Some remaining entries could not be evicted." });
      } else if (result.entriesEvicted > 0) {
        setNotice({ ok: true, text: `Evicted ${result.entriesEvicted} eligible entr${result.entriesEvicted === 1 ? "y" : "ies"} (${formatBytes(result.bytesFreed)} freed).` });
      } else {
        setNotice({ ok: true, text: "Artwork cache is within the configured limit." });
      }
    });
  };

  const clearCache = () => {
    if (!window.confirm("Clear cached artwork? Artwork currently in use will be skipped.")) return;
    void run("clear", () => artworkCacheApi.clear(), async (result: ClearCacheResult) => {
      syncForm(await artworkCacheApi.getStatus());
      setNotice({ ok: result.entriesFailed === 0, text: `Removed ${result.entriesRemoved} entries (${formatBytes(result.bytesRemoved)}). ${result.entriesProtected} protected and ${result.entriesFailed} failed.` });
    });
  };

  return (
    <section className="settings-card" aria-label="Artwork cache">
      <CacheControls artwork status={status} busy={busy} loading={loading} limitGb={limitGb} unlimited={unlimited}
        setLimitGb={setLimitGb} setUnlimited={setUnlimited} applyLimit={applyLimit}
        enforceLimit={enforceLimit} clearCache={clearCache} />
      {error && <p className="mt-3 text-sm text-danger" role="status">Artwork cache status error: {error} <button type="button" className="underline" onClick={() => void loadStatus(true)}>Retry</button></p>}
      {notice && <p className={cn("mt-3 text-sm", notice.ok ? "text-fg-dim" : "text-danger")} role="status">{notice.text}</p>}
    </section>
  );
}
