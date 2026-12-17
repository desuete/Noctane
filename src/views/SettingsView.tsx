import { openUrl } from "@tauri-apps/plugin-opener";
import { useCallback, useEffect, useState } from "react";
import { downloadDir } from "@tauri-apps/api/path";
import { open } from "@tauri-apps/plugin-dialog";
import { useSearchHistory } from "@/store/searchHistory";
import { ImportMusicButton } from "./LibraryGate";
import { Bell, Copy, ExternalLink, Info, Keyboard, LibraryBig, Palette, Shield, SlidersHorizontal, Headphones, Check, CircleAlert, Database, Disc3, Download, FolderOpen, KeyRound, Loader2, LogIn, LogOut, Music, PlugZap, RefreshCw, RotateCcw, Save, Search, Settings, User, Zap } from "lucide-react";
import { AccountIdentity } from "@/components/ui/AccountIdentity";
import { Button } from "@/components/ui/Button";
import { NoctaneMark } from "@/components/ui/NoctaneMark";
import { SettingRange } from "@/components/settings/SettingRange";
import { version } from "../../package.json";
import "@/components/settings/settings.css";
import { cn } from "@/utils/cn";
import { catalogApi } from "@/services/catalogApi";
import { authApi } from "@/services/authApi";
import { cacheApi, type CacheStatus, type ClearCacheResult, type EnforceCacheLimitResult } from "@/services/cacheApi";
import { discordApi } from "@/services/discordApi";
import { artworkLogOpen, perfLogExport, perfLogOpenFolder } from "@/services/perfApi";
import { clearDiscordActivity, discordText, setDiscordSettings, syncDiscordPresence, refreshConnectionStatus } from "@/services/discordPresence";
import { errorMessage, libraryApi, onScanProgress, pickMusicFolders } from "@/services/libraryApi";
import { currentTrack, usePlayerStore, useProgressStore } from "@/store/playerStore";
import { useCatalogStore } from "@/store/catalogStore";
import { useLibraryStore } from "@/store/libraryStore";
import { navigate } from "@/store/navigationStore";
import { useAuthStore } from "@/store/authStore";
import { selectionAccent, selectionAccents, useSettingsStore } from "@/store/settingsStore";
import type { ProviderInfo, ProviderState } from "@/types/catalog";
import { DEFAULT_DISCORD_SETTINGS, type DiscordSettings } from "@/types/catalog";
import { ArtworkCacheSection } from "@/components/settings/ArtworkCacheSection";
import { BackgroundStudio } from "@/components/settings/BackgroundStudio";
import { useNativePreference } from "@/components/settings/useNativePreference";
import { settingsApi, type AudioPreferences, type WindowPreferences } from "@/services/settingsApi";
import { useListeningHistoryStore } from "@/store/listeningHistoryStore";
import { formatDuration } from "@/utils/format";
import { BYTES_PER_GB, CacheControls, formatBytes, limitInputFromStatus } from "@/components/settings/CacheControls";
import { supabaseApi } from "@/services/supabaseApi";

const STATE_LABELS: Record<ProviderState, string> = {
  connected: "Connected",
  availableWithoutAccount: "Available, no account needed",
  requiresApiKey: "Requires API key",
  requiresCommercialAccess: "Approval required",
  disabled: "Disabled",
  unverified: "Not verified",
  temporarilyUnavailable: "Temporarily unavailable",
};

const GOOD: ProviderState[] = ["connected", "availableWithoutAccount"];

function providerDescription(provider: ProviderInfo) {
  if (provider.enabled && provider.state === "disabled") return "Finish setting up this connection to use it.";
  if (provider.id === "youtubemusic") return "Search for music, browse releases and play available songs without signing in.";
  if (provider.id === "soundcloud") return "Connect your SoundCloud account with approved access to stream full tracks.";
  if (provider.statusMessage?.includes("NOCTANE_MASSIVEMUSIC_USER_ID")) {
    return "Search is available. Playback requires a user ID for listening reports.";
  }
  return "Access the MassiveMusic catalog through a commercial agreement.";
}

function when(seconds: number | null): string {
  return seconds ? new Date(seconds * 1000).toLocaleString() : "never";
}

function Switch({ checked, onChange, label, disabled }: { checked: boolean; onChange: (on: boolean) => void; label: string; disabled?: boolean }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      aria-label={label}
      title={label}
      onClick={() => onChange(!checked)}
      className="settings-switch"
    >
      <span aria-hidden="true" />
    </button>
  );
}

function Credentials({ provider, run, busy }: { provider: ProviderInfo; run: (job: () => Promise<void>, ok?: string) => void; busy: boolean }) {
  const [values, setValues] = useState<Record<string, string>>({});
  const filled = Object.fromEntries(Object.entries(values).filter(([, v]) => v.trim()));
  const anyConfigured = provider.credentials.some((c) => c.configured);

  return (
    <form
      className="mt-3 flex flex-col gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        if (Object.keys(filled).length === 0) return;
        run(async () => {
          await catalogApi.configureProvider(provider.id, filled);
          setValues({});
        }, "Verified with the provider and saved.");
      }}
    >
      <div className="flex flex-wrap gap-2">
        {provider.credentials.map((c) => (
          <label key={c.key} className="flex min-w-0 flex-col gap-1 text-xs text-fg-faint">
            {c.label}
            <input
              name={c.key} type={c.secret ? "password" : "text"}
              value={values[c.key] ?? ""}
              onChange={(e) => setValues((v) => ({ ...v, [c.key]: e.target.value }))}
              placeholder={c.configured ? "Set (enter a new one to replace)" : "Not set"}
              autoComplete="off"
              spellCheck={false}
              className="w-64"
            />
          </label>
        ))}
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <Button type="submit" variant="primary" disabled={busy || Object.keys(filled).length === 0}>
          <KeyRound className="h-4 w-4" />
          Verify and save
        </Button>
        {anyConfigured && (
          <>
            <Button disabled={busy} onClick={() => run(() => catalogApi.checkProvider(provider.id), "Connection works.")}>
              <PlugZap className="h-4 w-4" />
              Test connection
            </Button>
            <Button variant="ghost" className="settings-danger" disabled={busy} onClick={() => run(() => catalogApi.clearCredentials(provider.id), "Credentials removed.")}>
              Remove credentials
            </Button>
          </>
        )}
      </div>
    </form>
  );
}

function ProviderCard({ provider, onChanged }: { provider: ProviderInfo; onChanged: () => void }) {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);
  const good = GOOD.includes(provider.state);
  const Icon = good ? Check : CircleAlert;

  const run = (job: () => Promise<void>, ok?: string) => {
    if (busy) return;
    setBusy(true);
    setMessage(null);
    job()
      .then(() => ok && setMessage({ ok: true, text: ok }))
      .catch((e) => setMessage({ ok: false, text: errorMessage(e) }))
      .finally(() => {
        setBusy(false);
        onChanged();
        void useCatalogStore.getState().loadHome(true);
      });
  };

  return (
    <li className="settings-card">
      <div className="settings-heading">
        <Music aria-hidden="true" />
        <h3>{provider.name}</h3>
        <span className="settings-badge" data-active={good}>
          <Icon size={14} aria-hidden="true" />
          {STATE_LABELS[provider.state]}
        </span>
        <span className="ml-auto flex items-center gap-2 text-xs text-fg-faint">
          {provider.enabled ? "On" : "Off"}
          <Switch
            checked={provider.enabled}
            disabled={busy}
            label={`${provider.enabled ? "Turn off" : "Turn on"} ${provider.name}`}
            onChange={(on) => run(async () => {
              await catalogApi.setEnabled(provider.id, on);
              if (!on && provider.id === "youtubemusic") useCatalogStore.setState({ home: null });
            })}
          />
        </span>
      </div>
      <p className="mt-2 text-sm text-fg-dim">{providerDescription(provider)}</p>
      {provider.lastCheckError && <p role="alert" className="mt-2 text-sm text-danger">Last check failed. {provider.lastCheckError}</p>}
      {provider.credentials.length > 0 && <Credentials provider={provider} run={run} busy={busy} />}
      {provider.credentials.length === 0 && provider.enabled && (
        <div className="mt-3 flex flex-wrap items-center gap-3">
          <Button disabled={busy} onClick={() => run(() => catalogApi.checkProvider(provider.id), "Connection works.")}>Test connection</Button>
          {provider.lastCheckedAt && <span className="text-xs text-fg-faint">Last connected {when(provider.lastCheckedAt)}</span>}
        </div>
      )}
      {provider.approvalRequired && (
        <label className="mt-3 flex items-start gap-2 text-xs text-fg-dim">
          <input
            type="checkbox"
            checked={provider.approved}
            disabled={busy}
            onChange={(e) => run(() => catalogApi.setApproved(provider.id, e.target.checked))}
            className="mt-0.5"
          />
          <span>I confirm that {provider.approvalRequired}</span>
        </label>
      )}
      {busy && <p role="status" className="mt-2 flex items-center gap-2 text-sm text-fg-dim"><Loader2 className="h-4 w-4 animate-spin" /> Working…</p>}
      {message && <p className={cn("mt-2 text-sm", message.ok ? "text-fg-dim" : "text-danger")} role="status">{message.text}</p>}
    </li>
  );
}

function AudioEngineRow() {
  const engine = usePlayerStore((s) => s.engine);
  return (
    <SettingRow title="Audio engine" detail={engine === "html"
      ? "Some streaming sources and audio effects are unavailable with basic playback."
      : "Your desktop player handles local files and streaming music."}>
      <span className="settings-badge" data-active={engine === "mpv"}>
        {engine === "mpv" ? "Native" : engine === "html" ? "Basic" : "Starts with the first track"}
      </span>
    </SettingRow>
  );
}

function GoogleAccountCard() {
  const [status, setStatus] = useState<{ connected: boolean; email: string | null; name: string | null; picture: string | null; expiresAt: number | null } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [attemptId, setAttemptId] = useState<string | null>(null);

  const loadStatus = useCallback(async () => {
    try {
      setStatus(await authApi.status());
      setError(null);
    } catch (error) {
      setError(errorMessage(error));
    }
  }, []);

  useEffect(() => { void loadStatus(); }, [loadStatus]);

  const startConnect = async () => {
    setBusy(true);
    setError(null);
    setMessage(null);
    try {
      const response = await authApi.connect(clientId.trim() || undefined, clientSecret.trim() || undefined);
      setClientSecret("");
      setAttemptId(response.attemptId);
      setMessage({ ok: true, text: "Complete sign-in in your browser, then click ‘I’ve signed in’." });
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setBusy(false);
    }
  };

  const completeConnect = async () => {
    if (!attemptId) {
      setError("No sign-in session started. Click 'Connect Google Account' first.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      setStatus(await authApi.callback(attemptId));
      setAttemptId(null);
      setMessage({ ok: true, text: "Google account connected." });
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  const doDisconnect = async () => {
    setBusy(true);
    setError(null);
    try {
      await authApi.disconnect();
      setStatus({ connected: false, email: null, name: null, picture: null, expiresAt: null });
      setMessage({ ok: true, text: "Google account disconnected." });
    } catch (e) {
      await loadStatus();
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="settings-card">
      <div className="settings-heading mb-2">
        <User aria-hidden="true" />
        <h3>Google Account</h3>
        {status && <span className="settings-badge ml-auto" data-active={status.connected}>{status.connected ? "Connected" : "Not connected"}</span>}
      </div>
      {!status && !error && <p role="status" className="text-sm text-fg-dim">Checking connection status…</p>}
      {!status && error && <Button onClick={() => void loadStatus()}>Retry Google status</Button>}
      {status && !status.connected && (
        <>
          <div className="space-y-3">
            <details className="settings-connection">
              <summary>Google connection settings</summary>
              <label className="settings-row">Google OAuth client ID
                <input type="text" spellCheck={false} autoComplete="off" name="google-client" value={clientId} onChange={(e) => setClientId(e.target.value)}
                  placeholder="Use the saved client ID" className="app-input h-9 w-64 px-3" />
              </label>
              <label className="settings-row">Google desktop client secret
                <input type="password" name="google-secret" autoComplete="off" value={clientSecret} onChange={(e) => setClientSecret(e.target.value)}
                  placeholder="Use the saved client secret" className="app-input h-9 w-64 px-3" />
              </label>
            </details>
            <div className="settings-actions">
              <Button onClick={startConnect} disabled={busy} className="flex items-center gap-2"><LogIn className="h-4 w-4" />Connect Google Account</Button>
              {attemptId && <Button onClick={completeConnect} disabled={busy} variant="primary" className="flex items-center gap-2"><Check className="h-4 w-4" />I've signed in</Button>}
            </div>
          </div>
          <p className="mt-2 text-xs text-fg-faint">
            Connect to access your Google account data. Music playback works separately.
          </p>
        </>
      )}
      {status?.connected && (
        <div className="space-y-3">
          <div className="flex items-center gap-3">
            {status.picture && <img src={status.picture} alt="" width="40" height="40" referrerPolicy="no-referrer" onError={(event) => { event.currentTarget.hidden = true; }} className="h-10 w-10 rounded-full" />}
            <div>
              <p className="font-medium">{status.name || status.email || "Google Account"}</p>
              {status.name && <p className="text-xs text-fg-faint">{status.email}</p>}
            </div>
          </div>
          <Button onClick={doDisconnect} disabled={busy} variant="ghost" className="settings-danger"><LogOut className="h-4 w-4" />Disconnect</Button>
        </div>
      )}
      {error && <p role="alert" className="mt-2 text-sm text-danger">{error}</p>}
      {message && <p className={cn("mt-2 text-sm", message.ok ? "text-fg-dim" : "text-danger")} role="status">{message.text}</p>}
      {busy && <p role="status" className="mt-2 flex items-center gap-2 text-sm text-fg-dim"><Loader2 className="h-4 w-4 animate-spin" /> Working…</p>}
    </div>
  );
}

function DiscordProgress() {
  const position = useProgressStore((s) => Math.floor(s.positionMs / 1000));
  const duration = useProgressStore((s) => Math.floor(s.durationMs / 1000));
  return duration > 0 ? <div className="tabular-nums">{formatDuration(position * 1000)} / {formatDuration(duration * 1000)}</div> : null;
}

function DiscordRichPresenceCard() {
  const [settings, setSettings] = useState<DiscordSettings>(DEFAULT_DISCORD_SETTINGS);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);
  const [loadedSettings, setLoadedSettings] = useState(false);
  const track = usePlayerStore(currentTrack);
  const status = usePlayerStore((s) => s.status);

  const refresh = useCallback(async () => {
    try {
      const loaded = await discordApi.getSettings();
      const next = { ...DEFAULT_DISCORD_SETTINGS, ...loaded };
      setSettings(next);
      setLoadedSettings(true);
      const status = await refreshConnectionStatus();
      setConnectionStatusText(status);
    } catch (e) {
      setMessage({ ok: false, text: errorMessage(e) });
    }
  }, []);

  useEffect(() => {
    void refresh();
    const interval = setInterval(async () => {
      const status = await refreshConnectionStatus();
      setConnectionStatusText(status);
    }, 5000);
    return () => clearInterval(interval);
  }, [refresh]);

  const setConnectionStatusText = (status: "connected" | "not_running" | "failed" | "disconnected") => {
    setConnectionStatusLabel(
      status === "connected" ? "Connected"
        : status === "not_running" ? "Discord not running"
        : status === "failed" ? "Connection failed"
        : "Disconnected"
    );
  };

  const [connectionStatusLabel, setConnectionStatusLabel] = useState("Checking…");

  const set = <K extends keyof DiscordSettings>(key: K, value: DiscordSettings[K]) => setSettings((s) => ({ ...s, [key]: value }));

  const save = async (applyPresence = true) => {
    setBusy(true);
    setMessage(null);
    try {
      const next = { ...settings };
      await discordApi.setSettings(next);
      setDiscordSettings(next, false);
      setSettings(next);
      if (!next.enabled) {
        setConnectionStatusLabel("Disconnected");
      } else if (applyPresence) {
        await syncDiscordPresence(true);
        const status = await refreshConnectionStatus();
        setConnectionStatusText(status);
      }
      setMessage({ ok: true, text: next.enabled ? "Discord Rich Presence settings saved." : "Discord Rich Presence disabled and cleared." });
    } catch (e) {
      setMessage({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(false);
    }
  };

  const clearNow = async () => {
    setBusy(true);
    try {
      await clearDiscordActivity();
      setMessage({ ok: true, text: "Discord presence cleared." });
    } catch (e) {
      setMessage({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(false);
    }
  };

  const privateSession = useSettingsStore((state) => state.privateSession);
  const shareListening = useSettingsStore((state) => state.shareListening);
  const preview = (() => {
    if (!loadedSettings) return message?.ok === false ? "Reload Discord settings to see a preview." : "Loading settings…";
    if (privateSession || !shareListening) return "Listening activity is private.";
    if (!settings.enabled) return "Rich Presence is disabled.";
    if (settings.displayMode === "disabled") return "Display mode is disabled.";
    if (!track || status === "idle") return "No track is currently playing.";
    if (settings.hideLocalFiles && track.source.kind === "local") return "Local files are hidden from presence.";
    if (settings.hideYoutubeMusic && track.source.kind === "catalog" && track.source.provider === "youtubemusic") return "YouTube tracks are hidden from presence.";
    const minimal = settings.displayMode === "minimal";
    const current = settings.displayMode === "current_track";
    const art = current && settings.showArtwork && settings.useAlbumArtwork && track.artworkSrc?.startsWith("https://")
      ? track.artworkSrc : null;
    const logo = settings.showNoctaneLogo || settings.useNoctaneBranding;
    const parts = [settings.showArtist && track.artistName, settings.showAlbum && track.albumTitle,
      settings.showStatus && (status === "paused" ? "Paused" : "Playing")].filter(Boolean);
    const minimalText = status === "paused" ? "Paused in Noctane" : "Listening in Noctane";
    const details = minimal ? (settings.showStatus ? minimalText : "Noctane")
      : current ? (settings.showTitle ? discordText(track.title) : "Listening in Noctane")
      : settings.customDetails || "Listening in Noctane";
    const state = minimal ? "" : current ? discordText(parts.join(" • ")) : settings.customState;
    return <div className="settings-actions">
      {art ? <img src={art} alt="" width={44} height={44} className="rounded-md" referrerPolicy="no-referrer" />
        : logo && <NoctaneMark className="w-10 text-accent" />}
      <div className="min-w-0 flex-1">
        <strong>{details}</strong>
        {state && <div>{state}</div>}
        {current && settings.showTimestamps && status === "playing" && <DiscordProgress />}
      </div>
    </div>;
  })();

  return (
    <section className="settings-card">
      <div className="settings-heading">
        <Disc3 aria-hidden="true" />
        <h3>Discord Rich Presence</h3>
        <span role="status" className="settings-badge" data-active={connectionStatusLabel === "Connected"}>
          <span className="sr-only">Connection status</span>
          {connectionStatusLabel}
        </span>
        <span className="ml-auto flex items-center gap-2 text-xs text-fg-faint">
          {settings.enabled ? "On" : "Off"}
          <Switch checked={settings.enabled} disabled={busy || !loadedSettings} label={settings.enabled ? "Disable Discord Rich Presence" : "Enable Discord Rich Presence"} onChange={(on) => set("enabled", on)} />
        </span>
      </div>
      <p className="text-sm text-fg-dim">
        Share what you’re playing with Discord on this computer. Your file paths stay private.
      </p>
      <SettingRow title="Display mode">
        <select aria-label="Display mode" disabled={busy || !loadedSettings} value={settings.displayMode} onChange={(e) => set("displayMode", e.target.value as DiscordSettings["displayMode"])}>
          <option value="current_track">Current track</option>
          <option value="custom_text">Custom text</option>
          <option value="minimal">Minimal</option>
          <option value="disabled">Disabled</option>
        </select>
      </SettingRow>
      {settings.displayMode === "custom_text" && <div className="settings-columns mb-4">
        <label className="flex flex-col gap-1 text-xs text-fg-faint">
          Custom details
          <input type="text" autoComplete="off" name="details" disabled={busy} value={settings.customDetails} maxLength={128} onChange={(e) => set("customDetails", e.target.value)} />
        </label>
        <label className="flex flex-col gap-1 text-xs text-fg-faint">
          Custom state
          <input type="text" autoComplete="off" name="state" disabled={busy} value={settings.customState} maxLength={128} onChange={(e) => set("customState", e.target.value)} />
        </label>
      </div>}
      <div className="settings-columns text-sm text-fg-dim">
        {([
          ["Track details", [
            ["showTitle", "Show title"],
            ["showArtist", "Show artist"],
            ["showAlbum", "Show album"],
            ["showTimestamps", "Show elapsed time"],
            ["showStatus", "Show playback status"],
          ]],
          ["Artwork", [
            ["showArtwork", "Show online artwork"],
            ["useAlbumArtwork", "Prefer album artwork"],
            ["showNoctaneLogo", "Use Noctane logo for missing art"],
          ]],
          ["Privacy", [
            ["hideLocalFiles", "Hide local files"],
            ["hideYoutubeMusic", "Hide YouTube tracks"],
          ]],
        ] as const).map(([group, options]) => (
          <fieldset key={group} disabled={busy || !loadedSettings} className="min-w-0">
            <legend className="mb-1 font-semibold text-fg">{group}</legend>
            {options.map(([key, label]) => (
              <label key={key} className="flex items-center gap-2">
                <input type="checkbox" checked={settings[key]} onChange={(e) => set(key, e.target.checked)} />
                <span>{label}</span>
              </label>
            ))}
          </fieldset>
        ))}
      </div>
      {track && <div className="settings-actions mt-3 text-xs text-fg-faint">
        <span className="capitalize">{status}</span>
        <span className="min-w-0 flex-1">{track.title}{track.artistName ? ` — ${track.artistName}` : ""}</span>
        <DiscordProgress />
      </div>}
      <div className="settings-inset mt-4" role="group" aria-label="Discord preview">
        <div className="text-xs font-medium text-fg-faint">Preview</div>
        <div className="mt-1 text-sm text-fg">{preview}</div>
      </div>
      <div className="mt-4 flex flex-wrap items-center gap-2">
        {!loadedSettings && message && <Button onClick={() => void refresh()}>Reload Discord settings</Button>}
        <Button variant="primary" disabled={busy || !loadedSettings} onClick={() => void save(true)}><Save className="h-4 w-4" />Save and apply</Button>
        <Button disabled={busy || !loadedSettings} onClick={() => void save(false)}>Save</Button>
        <Button variant="ghost" disabled={busy} onClick={() => void clearNow()}>Clear presence</Button>
      </div>
      {busy && <p role="status" className="mt-2 flex items-center gap-2 text-sm text-fg-dim"><Loader2 className="h-4 w-4 animate-spin" /> Working…</p>}
      {message && <p className={cn("mt-2 text-sm", message.ok ? "text-fg-dim" : "text-danger")} role="status">{message.text}</p>}
    </section>
  );
}

function ArtworkDebugSection() {
  const [logPath, setLogPath] = useState<string | null>(null);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);

  const openLog = async () => {
    setMessage(null);
    try {
      const path = await artworkLogOpen();
      setLogPath(path);
    } catch (e) {
      setMessage({ ok: false, text: errorMessage(e) });
    }
  };

  return (
    <>
      <SettingRow title="Artwork debug log" detail="Open the artwork diagnostics file in your default text editor.">
        <Button onClick={openLog}><FolderOpen size={16} />Open Artwork Debug Log</Button>
      </SettingRow>
      {logPath && <p className="mt-2 text-xs text-fg-faint">Log file: {logPath}</p>}
      {message && <p className={cn("mt-2 text-sm", message.ok ? "text-fg-dim" : "text-danger")} role="status">{message.text}</p>}
    </>
  );
}

function ExportPlaybackDiagnostics() {
  const [exportPath, setExportPath] = useState<string | null>(null);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);

  const exportLog = async () => {
    setMessage(null);
    try {
      const path = await perfLogExport();
      setExportPath(path);
    } catch (e) {
      setMessage({ ok: false, text: errorMessage(e) });
    }
  };

  return (
    <>
      <SettingRow title="Playback diagnostics" detail="Export playback, stream resolution, prefetch and cache timings to the logs folder.">
        <div className="settings-actions">
          <Button onClick={exportLog} className="flex items-center gap-2">
            <Download className="h-4 w-4" /> Export Diagnostics
          </Button>
          <Button onClick={() => {
            setMessage(null);
            void perfLogOpenFolder().catch((error) => setMessage({ ok: false, text: errorMessage(error) }));
          }}><FolderOpen className="h-4 w-4" />Open log folder</Button>
        </div>
      </SettingRow>
      {exportPath && <p className="mt-2 text-xs text-fg-faint">Exported to: {exportPath}</p>}
      {message && <p className={cn("mt-2 text-sm", message.ok ? "text-fg-dim" : "text-danger")} role="status">{message.text}</p>}
    </>
  );
}

function CacheSection() {
  const [status, setStatus] = useState<CacheStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<null | "saveLimit" | "setUnlimited" | "clear" | "enforce">(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ ok: boolean; text: string } | null>(null);
  const [limitGb, setLimitGb] = useState("20");
  const [unlimited, setUnlimited] = useState(false);

  const syncForm = useCallback((s: CacheStatus) => {
    setStatus(s);
    setUnlimited(s.unlimited);
    setLimitGb(limitInputFromStatus(s));
  }, []);

  const loadStatus = useCallback(async (initial = false) => {
    if (initial) setLoading(true);
    try {
      const s = await cacheApi.getStatus();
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
    action: "saveLimit" | "setUnlimited" | "clear" | "enforce",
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
      await run("setUnlimited", () => cacheApi.setUnlimited(), async () => {
        const refreshed = await cacheApi.getStatus();
        syncForm(refreshed);
        setNotice({ ok: true, text: "Cache set to Unlimited. Size-based eviction is disabled." });
      });
      return;
    }
    const gb = Number(limitGb);
    if (!Number.isSafeInteger(Math.round(gb * BYTES_PER_GB)) || gb <= 0) {
      setNotice({ ok: false, text: "Enter a finite cache limit greater than 0 GB, or enable Unlimited." });
      return;
    }
    const bytes = Math.max(1, Math.round(gb * BYTES_PER_GB));
    await run("saveLimit", () => cacheApi.setLimit(bytes), async () => {
      let enforced;
      try {
        enforced = await cacheApi.enforceLimit();
      } catch (error) {
        syncForm((await cacheApi.getStatus()));
        setNotice({ ok: false, text: `Limit saved. Enforcement failed: ${errorMessage(error)}` });
        return;
      }
      syncForm(await cacheApi.getStatus());
      if (enforced.limitBytes != null && enforced.usageBytesAfter > enforced.limitBytes) {
        setNotice({ ok: false, text: "Limit saved. Some cache entries remain above the limit because they could not be evicted." });
      } else if (enforced.entriesEvicted > 0) {
        setNotice({ ok: true, text: `Cache limit set to ${formatBytes(bytes)}. Evicted ${enforced.entriesEvicted} eligible entr${enforced.entriesEvicted === 1 ? "y" : "ies"} (${formatBytes(enforced.bytesFreed)} freed).` });
      } else {
        setNotice({ ok: true, text: `Cache limit set to ${formatBytes(bytes)}.` });
      }
    });
  };

  const clearCache = async () => {
    if (busy) return;
    const confirmed = window.confirm(
      "Clear cached audio?\n\nEligible cached files will be removed. Files currently in use or protected will be skipped and not deleted.",
    );
    if (!confirmed) return;
    await run("clear", () => cacheApi.clear(), async (result: ClearCacheResult) => {
      const refreshed = await cacheApi.getStatus();
      syncForm(refreshed);
      const parts = [`Cleared ${result.entriesRemoved} entr${result.entriesRemoved === 1 ? "y" : "ies"} (${formatBytes(result.bytesRemoved)}).`];
      if (result.entriesProtected > 0) parts.push(`${result.entriesProtected} protected/in-use entr${result.entriesProtected === 1 ? "y was" : "ies were"} skipped.`);
      if (result.entriesFailed > 0) parts.push(`${result.entriesFailed} entr${result.entriesFailed === 1 ? "y" : "ies"} failed.`);
      setNotice({ ok: result.entriesFailed === 0, text: parts.join(" ") });
    });
  };

  const enforceLimit = async () => {
    if (busy) return;
    await run("enforce", () => cacheApi.enforceLimit(), async (result: EnforceCacheLimitResult) => {
      const refreshed = await cacheApi.getStatus();
      syncForm(refreshed);
      if (result.unlimited) {
        setNotice({ ok: true, text: "Unlimited mode: size-based eviction is disabled." });
      } else if (result.limitBytes != null && result.usageBytesAfter > result.limitBytes) {
        setNotice({ ok: false, text: "Cache is still above the limit. Some remaining entries could not be evicted." });
      } else if (result.entriesEvicted > 0) {
        setNotice({ ok: true, text: `Evicted ${result.entriesEvicted} eligible entr${result.entriesEvicted === 1 ? "y" : "ies"} (${formatBytes(result.bytesFreed)} freed).` });
      } else {
        setNotice({ ok: true, text: "Cache is within the configured limit." });
      }
    });
  };

  return (
    <section className="settings-card" aria-label="Audio cache">
      <CacheControls status={status} busy={busy} loading={loading} limitGb={limitGb} unlimited={unlimited}
        setLimitGb={setLimitGb} setUnlimited={setUnlimited} applyLimit={applyLimit}
        enforceLimit={enforceLimit} clearCache={clearCache} />
      {error && <p className="mt-3 text-sm text-danger" role="status">Cache status error: {error} <button type="button" className="underline" onClick={() => void loadStatus(true)}>Retry</button></p>}
      {notice && <p className={cn("mt-3 text-sm", notice.ok ? "text-fg-dim" : "text-danger")} role="status">{notice.text}</p>}
    </section>
  );
}

const SETTING_TABS: { id: string; label: string; icon: typeof Music; terms: string }[] = [
  { id: "account", label: "Account", icon: User, terms: "profile display name username email password Google sign in devices deletion" },
  { id: "general", label: "General", icon: SlidersHorizontal, terms: "language decimal mark startup launch minimised window tray open on updates" },
  { id: "playback", label: "Playback", icon: Headphones, terms: "volume autoplay gapless crossfade duration normalize silence output device audio quality equalizer" },
  { id: "shortcuts", label: "Shortcuts", icon: Keyboard, terms: "keyboard media keys global Ctrl Space track menu" },
  { id: "appearance", label: "Appearance", icon: Palette, terms: "theme color mode accent density interface sounds ambient glow reduce motion glass blur opacity" },
  { id: "background", label: "Personalization", icon: Zap, terms: "custom colors motion speed brightness film grain vignette saturation hue shift looks" },
  { id: "sources", label: "Integrations", icon: PlugZap, terms: "Discord YouTube Music SoundCloud MassiveMusic Rich Presence" },
  { id: "storage", label: "Cache", icon: Database, terms: "audio artwork limit unlimited disk usage" },
  { id: "library", label: "Library", icon: LibraryBig, terms: "music folders scan import" },
  { id: "downloads", label: "Downloads", icon: Download, terms: "folder local import offline music" },
  { id: "notifications", label: "Notifications", icon: Bell, terms: "track change playlist updates fullscreen releases news" },
  { id: "privacy", label: "Privacy", icon: Shield, terms: "private session listening history searches export sharing" },
  { id: "advanced", label: "Advanced", icon: Settings, terms: "hardware acceleration audio buffer exclusive performance overlay logging developer diagnostics reset" },
  { id: "about", label: "About", icon: Info, terms: "version updates terms of service licenses" },
];

function SettingRow({ title, detail, children }: { title: string; detail?: React.ReactNode; children?: React.ReactNode }) {
  return (
    <div className="settings-row">
      <div className="settings-label">{title}{detail && <div className="settings-detail">{detail}</div>}</div>
      {children}
    </div>
  );
}

function UnavailableRow({ title, detail }: { title: string; detail: string }) {
  return <SettingRow title={title} detail={detail}><span className="settings-badge">Unavailable</span></SettingRow>;
}

type AccountField = Parameters<typeof supabaseApi.updateUser>[0];

function AccountPanel() {
  const user = useAuthStore((s) => s.user);
  const status = useAuthStore((s) => s.session_status);
  const authBusy = useAuthStore((s) => s.loading || !s.initialized);
  const retrySession = useAuthStore((s) => s.refreshStatus);
  const canRetrySession = status === "stored_session_offline" || status === "restore_failed";
  const authError = useAuthStore((s) => s.error);
  const [active, setActive] = useState<AccountField | null>(null);
  const [value, setValue] = useState("");
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState<{ text: string; error?: boolean } | null>(null);
  const fields = [
    { field: "displayName", label: "Display name", type: "text", complete: "nickname", current: user?.name },
    { field: "username", label: "Username", type: "text", complete: "username", current: user?.username },
    { field: "email", label: "Email", type: "email", complete: "email", current: user?.email },
    { field: "password", label: "Password", type: "password", complete: "new-password", current: "" },
  ] as const;

  const closeEditor = () => { setActive(null); setValue(""); };
  const save = async (field: AccountField) => {
    if (!user || saving || authBusy) return;
    setSaving(true);
    setMessage(null);
    try {
      const updated = await supabaseApi.updateUser(field, value);
      if (useAuthStore.getState().user?.userId !== user.userId) return;
      useAuthStore.getState().applyStatus(updated);
      setMessage({ text: field === "email" && updated.email !== value.trim()
        ? "Email change requested. Check your email to confirm." : "Account change saved." });
      closeEditor();
    } catch (error) {
      setMessage({ text: errorMessage(error), error: true });
    } finally {
      setSaving(false);
    }
  };

  return <div className="settings-account">
    <section className="account-settings-header">
      <AccountIdentity />
      <div className="account-actions">
        {canRetrySession && <Button disabled={authBusy} onClick={() => void retrySession()}>Retry session</Button>}
        <Button disabled={authBusy} onClick={() => user ? navigate({ page: "profile", id: "me" }) : navigate({ page: "auth" })}>{user ? "View profile" : "Sign in"}</Button>
        {(user || ["stored_session_offline", "session_invalid", "refresh_required"].includes(status)) &&
          <Button variant="ghost" disabled={authBusy || saving} onClick={() => {
            closeEditor(); setMessage(null); void useAuthStore.getState().signOut();
          }}><LogOut size={16} aria-hidden="true" />Sign out</Button>}
      </div>
      {authError && <p role="status" className="w-full text-sm text-danger">{authError}</p>}
    </section>
    <section className="settings-card">
      <h3>Profile and sign-in</h3>
      {!user && <p className="mt-1 text-xs text-fg-dim">Sign in to edit your profile and email address.</p>}
      {fields.filter(({ field }) => field !== "password" || user?.provider === "email").map(({ field, label, type, complete, current }) => {
        const action = field === "displayName" ? "Edit display name" : `Change ${label.toLowerCase()}`;
        return <SettingRow key={field} title={label} detail={user && field !== "password" && active !== field
          ? current?.trim() || "Not set" : null}>
          {user && active === field ? <form className="account-edit" onSubmit={(event) => { event.preventDefault(); void save(field); }}>
            <input aria-label={`New ${label.toLowerCase()}`} className="app-input" type={type} name={field} spellCheck={false} autoComplete={complete} value={value} autoFocus
              onChange={(event) => setValue(event.target.value)} required disabled={saving} />
            <Button type="submit" variant="primary" disabled={saving || !value.trim()}>{saving ? "Saving…" : "Save"}</Button>
            <Button variant="ghost" disabled={saving} onClick={closeEditor}>Cancel</Button>
          </form> : <Button variant="ghost" disabled={!user || authBusy || saving} onClick={() => {
            setActive(field); setValue(current ?? ""); setMessage(null);
          }}>{action}</Button>}
        </SettingRow>;
      })}
      {message && <p role={message.error ? "alert" : "status"} className={cn("pt-2 text-sm", message.error ? "text-danger" : "text-fg-dim")}>{message.text}</p>}
    </section>
    <GoogleAccountCard />
    <section className="settings-card">
      <UnavailableRow title="Devices" detail="Your account doesn’t support a list of signed-in devices." />
      <UnavailableRow title="Account deletion" detail="You can’t delete this account from Noctane." />
    </section>
  </div>;
}

function NativeStatus({ loading, saving, error, reload }: {
  loading: boolean; saving: boolean; error: string | null; reload: () => Promise<void>;
}) {
  if (loading || saving) return <p role="status" className="text-sm text-fg-dim">{loading ? "Loading settings…" : "Saving settings…"}</p>;
  if (error) return <div role="status" className="settings-actions text-sm text-danger">{error}<Button onClick={() => void reload()}>Retry</Button></div>;
  return null;
}

function GeneralPanel() {
  const desktop = useNativePreference(settingsApi.desktop);
  const decimalMark = useSettingsStore((state) => state.decimalMark);
  const startupPage = useSettingsStore((state) => state.startupPage);
  const set = useSettingsStore((state) => state.setPreference);
  const window = desktop.value?.window;
  const changeWindow = (patch: Partial<WindowPreferences>) => void desktop.save(() => settingsApi.saveWindow(patch));
  const blocked = desktop.loading || desktop.saving || !window;
  return <>
    <NativeStatus {...desktop} />
    {desktop.value?.errors.map((error) => <p role="status" key={error} className="text-sm text-danger">{error}</p>)}
    <section className="settings-card">
      <h3>Language &amp; region</h3>
      <SettingRow title="Language" detail="English is the installed interface language."><select disabled aria-label="Language" className="app-input"><option>English</option></select></SettingRow>
      <SettingRow title="Decimal mark" detail="Used for numbers such as disk usage and import counts.">
        <select aria-label="Decimal mark" className="app-input" value={decimalMark} onChange={(e) => set("decimalMark", e.target.value as typeof decimalMark)}>
          <option value="system">System</option><option value="point">Point (1.5)</option><option value="comma">Comma (1,5)</option>
        </select>
      </SettingRow>
    </section>
    <section className="settings-card">
      <h3>Startup</h3>
      <SettingRow title="Launch when I sign in" detail="Open Noctane when you sign in to your computer.">
        <Switch label="Launch when I sign in" checked={desktop.value?.autostart === true} disabled={blocked || desktop.value?.autostart == null} onChange={(enabled) => void desktop.save(async (current) => ({ ...current, autostart: await settingsApi.autostart(enabled) }))} />
      </SettingRow>
      <SettingRow title="Start minimised" detail="Keep the main window minimised at launch."><Switch label="Start minimised" checked={window?.startMinimized ?? false} disabled={blocked} onChange={(startMinimized) => changeWindow({ startMinimized })} /></SettingRow>
      <SettingRow title="Open on" detail="The page displayed at the next launch.">
        <select aria-label="Open on" className="app-input" value={startupPage} onChange={(e) => set("startupPage", e.target.value as typeof startupPage)}>
          <option value="home">Home</option><option value="library">Library</option><option value="liked">Liked Songs</option><option value="search">Search</option>
        </select>
      </SettingRow>
    </section>
    <section className="settings-card">
      <h3>Window</h3>
      <SettingRow title="Show tray icon" detail="Access Noctane from the system tray."><Switch label="Show tray icon" checked={window?.showTray ?? false} disabled={blocked} onChange={(showTray) => changeWindow({ showTray, closeAction: !showTray && window?.closeAction === "tray" ? "minimize" : window?.closeAction ?? "quit" })} /></SettingRow>
      <SettingRow title="When I close the window" detail={!window?.showTray ? "Enable the tray icon to keep Noctane running in the tray." : undefined}>
        <select aria-label="When I close the window" className="app-input" value={window?.closeAction ?? "quit"} disabled={blocked} onChange={(e) => changeWindow({ closeAction: e.target.value as WindowPreferences["closeAction"] })}>
          <option value="quit">Quit Noctane</option><option value="minimize">Minimise</option><option value="tray" disabled={!window?.showTray}>Keep running in tray</option>
        </select>
      </SettingRow>
    </section>
    <section className="settings-card"><h3>Updates</h3><UnavailableRow title="Update automatically" detail="Check for updates manually in About." /></section>
  </>;
}

function AppearancePanel() {
  const theme = useSettingsStore((s) => s.theme);
  const accent = useSettingsStore((s) => selectionAccent(s.accent).color);
  const density = useSettingsStore((s) => s.density);
  const interfaceSounds = useSettingsStore((s) => s.interfaceSounds);
  const ambientGlow = useSettingsStore((s) => s.ambientGlow);
  const reduceMotion = useSettingsStore((s) => s.reduceMotion);
  const glassBlur = useSettingsStore((s) => s.glassBlur);
  const glassOpacity = useSettingsStore((s) => s.glassOpacity);
  const set = useSettingsStore((s) => s.setPreference);
  return <>
    <section className="settings-card">
      <h3>Theme</h3>
      <SettingRow title="Color mode" detail="System follows your desktop appearance.">
        <select aria-label="Color mode" value={theme} className="app-input" onChange={(event) => {
          const value = event.currentTarget.value;
          if (value === "dark" || value === "light" || value === "system") set("theme", value);
        }}>
          <option value="dark">Dark</option>
          <option value="light">Light</option>
          <option value="system">System</option>
        </select>
      </SettingRow>
      <SettingRow title="Accent color" detail="Changes buttons, playback states, and focus indicators.">
        <div className="settings-swatches" role="group" aria-label="Accent color">
          {selectionAccents.map(({ color, label }) => (
            <button type="button" key={color} aria-label={`${label} accent`} title={label}
              aria-pressed={accent === color} onClick={() => set("accent", color)} style={{ backgroundColor: color }}>
              {accent === color && <Check size={16} strokeWidth={3} aria-hidden="true" />}
            </button>
          ))}
        </div>
      </SettingRow>
    </section>
    <section className="settings-card">
      <h3>Interface</h3>
      <SettingRow title="Density" detail="Adjust text size and spacing.">
        <select aria-label="Density" value={density} onChange={(e) => set("density", e.target.value as "comfortable" | "compact")}>
          <option value="comfortable">Comfortable</option><option value="compact">Compact</option>
        </select>
      </SettingRow>
      <SettingRow title="Interface sounds" detail="Play sounds for clicks and navigation.">
        <Switch label="Interface sounds" checked={interfaceSounds} onChange={(value) => set("interfaceSounds", value)} />
      </SettingRow>
      <SettingRow title="Ambient glow" detail="Add subtle color behind the workspace and Now Playing artwork.">
        <Switch checked={ambientGlow} label="Ambient glow" onChange={(v) => set("ambientGlow", v)} />
      </SettingRow>
      <SettingRow title="Reduce motion" detail="Limit transitions and background movement.">
        <Switch checked={reduceMotion} label="Reduce motion" onChange={(v) => set("reduceMotion", v)} />
      </SettingRow>
    </section>
    <section className="settings-card">
      <h3>Glass</h3>
      <SettingRow title="Glass blur">
        <SettingRange label="Glass blur" max={50} value={glassBlur} display={`${glassBlur} px`} onChange={(v) => set("glassBlur", v)} />
      </SettingRow>
      <SettingRow title="Glass opacity">
        <SettingRange label="Glass opacity" min={2} max={30} value={glassOpacity} onChange={(v) => set("glassOpacity", v)} />
      </SettingRow>
    </section>
  </>;
}

function PlaybackPanel() {
  const volume = usePlayerStore((s) => s.volume);
  const setVolume = usePlayerStore((s) => s.setVolume);
  const engine = usePlayerStore((s) => s.engine);
  const autoplay = usePlayerStore((s) => s.autoplay);
  const audio = useNativePreference(settingsApi.audio);
  const devices = useNativePreference(settingsApi.audioDevices);
  const capabilities = useNativePreference(settingsApi.audioCapabilities);
  const disabled = audio.loading || audio.saving || audio.value == null || engine !== "mpv";
  const setAudio = (patch: Partial<AudioPreferences>) => void audio.save(() => settingsApi.saveAudio(patch));
  const { value } = audio;
  const output = value?.outputDevice ?? "auto";
  const crossfadeSeconds = value?.crossfadeSeconds ?? 0;
  const crossfadeAvailable = capabilities.value?.crossfade === true && !value?.exclusive;
  return <>
    <section className="settings-card">
      <h3>Listening</h3>
      <AudioEngineRow />
      <SettingRow title="Output volume" detail="Set the volume for Noctane.">
        <SettingRange label="Output volume" max={1} step={0.01} value={volume} display={`${Math.round(volume * 100)}%`} onChange={setVolume} />
      </SettingRow>
      <SettingRow title="Autoplay similar music" detail="Add recommendations as the queue runs low.">
        <Switch label="Autoplay similar music" checked={autoplay} onChange={usePlayerStore.getState().setAutoplay} />
      </SettingRow>
    </section>
    <section className="settings-card">
      <h3>Playback processing</h3>
      <NativeStatus {...audio} />
      {engine === "html" && <p className="py-2 text-sm text-fg-faint">Audio effects need native playback.</p>}
      <SettingRow title="Gapless playback" detail="Keep audio output open between tracks. Streams may still take time to load.">
        <Switch label="Gapless playback" checked={value?.gapless ?? false} disabled={disabled} onChange={(gapless) => setAudio({ gapless })} />
      </SettingRow>
      <SettingRow title="Crossfade" detail={
        !crossfadeAvailable
          ? "Requires native Linux playback with shared audio output."
          : "Overlaps automatic transitions for local tracks, YouTube Music, and SoundCloud. Manual skips and MassiveMusic use standard transitions."
      }>
        <Switch label="Crossfade" checked={crossfadeSeconds > 0} disabled={disabled || !crossfadeAvailable}
          onChange={(enabled) => setAudio({ crossfadeSeconds: enabled ? 4 : 0 })} />
      </SettingRow>
      <SettingRow title="Crossfade duration" detail={crossfadeSeconds ? undefined : "Turn on crossfade to choose a duration."}>
        <select aria-label="Crossfade duration" className="app-input" value={crossfadeSeconds}
          disabled={disabled || !crossfadeAvailable || crossfadeSeconds === 0}
          onChange={(event) => setAudio({ crossfadeSeconds: Number(event.currentTarget.value) })}>
          <option value={0}>Off</option>
          {Array.from({ length: 12 }, (_, index) => index + 1).map((seconds) =>
            <option key={seconds} value={seconds}>{seconds} s</option>)}
        </select>
      </SettingRow>
      <SettingRow title="Normalize volume" detail="Applies track ReplayGain when the recording includes it.">
        <Switch label="Normalize volume" checked={value?.normalize ?? false} disabled={disabled} onChange={(normalize) => setAudio({ normalize })} />
      </SettingRow>
      <SettingRow title="Skip silence" detail="Removes sustained silence below −55 dB.">
        <Switch label="Skip silence" checked={value?.skipSilence ?? false} disabled={disabled} onChange={(skipSilence) => setAudio({ skipSilence })} />
      </SettingRow>
    </section>
    <section className="settings-card">
      <h3>Output and quality</h3>
      <SettingRow title="Output device" detail={output !== "auto" && devices.value ? devices.value?.find((device) => device.name === output)?.description ?? "Selected device unavailable" : undefined}>
        <select aria-label="Output device" className="app-input" value={output} disabled={disabled || devices.loading} onChange={(e) => setAudio({ outputDevice: e.target.value })}>
          <option value="auto">System default</option>
          {output !== "auto" && !devices.value?.some((device) => device.name === output) && <option value={output}>{output} (unavailable)</option>}
          {devices.value?.filter((device) => device.name !== "auto").map((device) => <option value={device.name} key={device.name}>{device.description}</option>)}
        </select>
      </SettingRow>
      {engine === "mpv" && <NativeStatus {...devices} />}
      <SettingRow title="YouTube Music audio quality" detail={
        value?.quality === "dataSaver"
          ? "Requests the lowest available audio-only format for new plays."
          : "Requests the best available audio-only format for new plays."
      }>
        <select aria-label="YouTube Music audio quality" className="app-input"
          value={value?.quality ?? "bestAvailable"} disabled={disabled}
          onChange={(event) => {
            const quality = event.currentTarget.value;
            if (quality === "bestAvailable" || quality === "dataSaver") setAudio({ quality });
          }}>
          <option value="bestAvailable">Best available</option>
          <option value="dataSaver" disabled={capabilities.value?.youtubeDataSaver !== true}>
            {capabilities.value?.youtubeDataSaver === false ? "Data saver (unavailable)" : "Data saver"}
          </option>
        </select>
      </SettingRow>
      {engine === "mpv" && <NativeStatus {...capabilities} />}
      <SettingRow title="Equalizer">
        <select aria-label="Equalizer" className="app-input" value={value?.equalizer ?? "flat"} disabled={disabled} onChange={(e) => setAudio({ equalizer: e.target.value as AudioPreferences["equalizer"] })}>
          <option value="flat">Flat</option><option value="bass">Bass boost</option><option value="treble">Treble boost</option>
        </select>
      </SettingRow>
    </section>
  </>;
}

const LEGACY_FOLDERS = "noctane.library-folders";

async function loadLibraryFolders() {
  const saved = await settingsApi.folders();
  if (saved !== null) return saved;
  const legacy = localStorage.getItem(LEGACY_FOLDERS);
  if (legacy === null) return [];
  const paths: unknown = JSON.parse(legacy);
  if (!Array.isArray(paths) || !paths.every((path) => typeof path === "string")) {
    throw new Error("The old music folder list could not be read.");
  }
  const migrated = await settingsApi.saveFolders(paths, true);
  localStorage.removeItem(LEGACY_FOLDERS);
  return migrated;
}

function LibraryPanel() {
  const libraryFolders = useNativePreference(loadLibraryFolders);
  const folders = libraryFolders.value ?? [];
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [progress, setProgress] = useState<{ processed: number; total: number; currentPath: string } | null>(null);
  const refresh = useLibraryStore((s) => s.refresh);
  useEffect(() => {
    let disposed = false;
    let off: (() => void) | undefined;
    void onScanProgress((report) => {
      if (!disposed) setProgress(report);
    }).then((unlisten) => {
      if (disposed) unlisten();
      else off = unlisten;
    }).catch((error) => {
      if (!disposed) setMessage(`Could not subscribe to scan progress: ${errorMessage(error)}`);
    });
    return () => {
      disposed = true;
      off?.();
    };
  }, []);
  const scan = async (paths: string[]) => {
    if (!paths.length || busy) return;
    setBusy(true);
    setProgress(null);
    setMessage("Scanning selected folders…");
    try {
      const report = await libraryApi.importPaths(paths);
      await refresh();
      setMessage(`Scan finished. ${report.added} added, ${report.skipped} unchanged, ${report.failed.length} failed.`);
    } catch (error) {
      setMessage(`Scan failed: ${errorMessage(error)}`);
    } finally {
      setBusy(false);
      setProgress(null);
    }
  };
  const addFolders = () => libraryFolders.save(async (current) => {
    const paths = await pickMusicFolders();
    if (!paths.length) return current;
    const saved = await settingsApi.saveFolders([...new Set([...current, ...paths])]);
    await scan(paths);
    return saved;
  });
  const disabled = busy || libraryFolders.loading || libraryFolders.saving || libraryFolders.value == null;
  return <>
    <section className="settings-card">
      <div className="settings-heading justify-between"><h3>Music folders</h3><Button variant="primary" disabled={disabled} onClick={() => void addFolders()}><FolderOpen className="h-4 w-4" />Add folder</Button></div>
      <NativeStatus {...libraryFolders} />
      <p className="my-2 text-xs text-fg-faint">Adding or rescanning a folder imports music from all its subfolders. Removing it here keeps previously imported tracks.</p>
      {folders.length ? <ul className="divide-y divide-line">{folders.map((folder) =>
        <li key={folder} className="settings-actions py-3"><FolderOpen size={16} aria-hidden="true" /><span className="min-w-0 flex-1 select-text" title={folder}>{folder}</span>
          <Button disabled={disabled} onClick={() => void scan([folder])}>Rescan</Button>
          <Button disabled={disabled} variant="ghost" className="settings-danger" onClick={() => void libraryFolders.save((current) => settingsApi.saveFolders(current.filter((path) => path !== folder)))}>Remove</Button>
        </li>)}</ul> : libraryFolders.value && <p className="settings-inset mt-4 text-sm text-fg-dim">No folders selected.</p>}
      {folders.length > 1 && <Button disabled={disabled} onClick={() => void scan(folders)}><RefreshCw className="h-4 w-4" />Rescan all</Button>}
      {(busy && progress) && <p role="status" className="mt-2 text-xs text-fg-faint">{progress.processed}/{progress.total}: {progress.currentPath}</p>}
      {message && <p className="mt-2 text-sm text-fg-dim" role="status">{message}</p>}
    </section>
    <p className="text-sm text-fg-dim">To sort your library, select a column heading in Songs.</p>
  </>;
}

function NotificationsPanel() {
  const trackNotifications = useSettingsStore((state) => state.trackNotifications);
  const playlistNotifications = useSettingsStore((state) => state.playlistNotifications);
  const muteFullscreen = useSettingsStore((state) => state.muteFullscreenNotifications);
  const set = useSettingsStore((state) => state.setPreference);
  return <>
    <section className="settings-card">
      <h3>Desktop notifications</h3>
      <SettingRow title="Track change notifications" detail="Show a desktop notification when a different track starts.">
        <Switch label="Track change notifications" checked={trackNotifications} onChange={(value) => set("trackNotifications", value)} />
      </SettingRow>
      <SettingRow title="Playlist updates" detail="Show a notification for changes to local library playlists.">
        <Switch label="Playlist updates" checked={playlistNotifications} onChange={(value) => set("playlistNotifications", value)} />
      </SettingRow>
      <SettingRow title="Do not disturb when fullscreen" detail="Silence desktop notifications while an app is in full screen.">
        <Switch label="Do not disturb when fullscreen" checked={muteFullscreen} onChange={(value) => set("muteFullscreenNotifications", value)} />
      </SettingRow>
    </section>
    <section className="settings-card">
      <h3>News and releases</h3>
      <UnavailableRow title="New releases" detail="New release alerts aren’t available yet." />
      <UnavailableRow title="Product news and tips" detail="Noctane doesn’t send product announcements." />
    </section>
  </>;
}

function KeyCombo({ keys }: { keys: string }) {
  return <span className="settings-keys">
    {keys.split(" ").map((key) => <kbd key={key}>{key}</kbd>)}
  </span>;
}

function ShortcutsPanel() {
  const desktop = useNativePreference(settingsApi.desktop);
  const disabled = desktop.loading || desktop.saving || !desktop.value?.shortcutsAvailable;
  const change = (patch: Partial<WindowPreferences>) => void desktop.save(() => settingsApi.saveWindow(patch));
  return <>
    <section className="settings-card">
      <h3>In Noctane</h3>
      <SettingRow title="Jump to anything"><KeyCombo keys="Ctrl K" /></SettingRow>
      <SettingRow title="Play / pause"><KeyCombo keys="Space" /></SettingRow>
      <SettingRow title="Next track"><KeyCombo keys="Ctrl →" /></SettingRow>
      <SettingRow title="Previous track"><KeyCombo keys="Ctrl ←" /></SettingRow>
      <SettingRow title="Track menu" detail="Focus a track action, then open its menu."><span className="settings-actions"><KeyCombo keys="Tab" /> then <KeyCombo keys="Enter" /></span></SettingRow>
    </section>
    <section className="settings-card">
      <h3>System controls</h3>
      <NativeStatus {...desktop} />
      {desktop.value?.shortcutsAvailable === false && <p role="status" className="text-sm text-fg-dim">Desktop shortcuts are unavailable in this session.</p>}
      {desktop.value?.errors.map((error) => <p role="status" key={error} className="text-sm text-danger">{error}</p>)}
      <SettingRow title="Use media keys"><Switch label="Use media keys" checked={desktop.value?.window.mediaKeys ?? false} disabled={disabled} onChange={(mediaKeys) => change({ mediaKeys })} /></SettingRow>
      <SettingRow title="Global shortcuts" detail={
        <div className="settings-actions mt-2">
          <KeyCombo keys="Ctrl Shift Space" /><KeyCombo keys="Ctrl Shift →" /><KeyCombo keys="Ctrl Shift ←" />
        </div>
      }>
        <Switch label="Global shortcuts" checked={desktop.value?.window.globalShortcuts ?? false} disabled={disabled} onChange={(globalShortcuts) => change({ globalShortcuts })} />
      </SettingRow>
    </section>
  </>;
}

function PrivacyPanel() {
  const [message, setMessage] = useState("");
  const share = useSettingsStore((state) => state.shareListening);
  const privateSession = useSettingsStore((state) => state.privateSession);
  const set = useSettingsStore((state) => state.setPreference);
  const exportSettings = async () => {
    try {
      const { state } = JSON.parse(localStorage.getItem("noctane.settings") ?? "{}") as { state?: Record<string, unknown> };
      await navigator.clipboard.writeText(JSON.stringify(state ?? {}, null, 2));
      setMessage("Device settings copied to the clipboard.");
    } catch (error) {
      setMessage(`Could not copy settings: ${errorMessage(error)}`);
    }
  };
  return <>
    <section className="settings-card">
      <h3>Listening activity</h3>
      <SettingRow title="Share what I’m listening to" detail="Allows the Discord integration to display listening activity when enabled.">
        <Switch label="Share what I’m listening to" checked={share} onChange={(value) => set("shareListening", value)} />
      </SettingRow>
      <SettingRow title="Private session" detail="Pause listening history, recent searches and Discord activity.">
        <Switch label="Private session" checked={privateSession} onChange={(value) => set("privateSession", value)} />
      </SettingRow>
      <UnavailableRow title="Public profile" detail="Profiles are visible only on this device." />
      <SettingRow title="Send anonymous usage data" detail="No usage data is sent."><Switch label="Send anonymous usage data" checked={false} disabled onChange={() => {}} /></SettingRow>
    </section>
    <section className="settings-card">
      <h3>On this device</h3>
      <SettingRow title="Clear listening history" detail="Removes the tracks displayed in Recently Played.">
        <Button className="settings-danger" variant="ghost" onClick={() => {
          if (!window.confirm("Clear Recently Played on this device?")) return;
          try {
            useListeningHistoryStore.getState().clear();
            setMessage("Recently Played cleared.");
          } catch (error) {
            setMessage(`Could not clear the stored history: ${errorMessage(error)}`);
          }
        }}>Clear history</Button>
      </SettingRow>
      <SettingRow title="Recent searches" detail="Immediately remove saved searches from this device.">
        <Button className="settings-danger" variant="ghost" onClick={() => { useSearchHistory.getState().clear(); setMessage("Recent searches cleared."); }}>Clear searches</Button>
      </SettingRow>
      <SettingRow title="Export my settings" detail="Copy preferences to the clipboard, including saved looks and your downloads folder.">
        <Button onClick={() => void exportSettings()}><Copy className="h-4 w-4" />Copy export</Button>
      </SettingRow>
    </section>
    {message && <p className="text-sm text-fg-dim" role="status">{message}</p>}
  </>;
}

const RELEASES_PAGE = "https://github.com/xlow12345/noctane-player-project/releases";
const LICENSES = [
  ["Tauri", "https://github.com/tauri-apps/tauri#license"],
  ["React", "https://github.com/facebook/react/blob/main/LICENSE"],
  ["TypeScript", "https://github.com/microsoft/TypeScript/blob/main/LICENSE.txt"],
  ["SQLite", "https://www.sqlite.org/copyright.html"],
  ["mpv", "https://github.com/mpv-player/mpv/blob/master/Copyright"],
] as const;

function AboutPanel() {
  const [busy, setBusy] = useState(false);
  const [licenses, setLicenses] = useState(false);
  const [status, setStatus] = useState("");
  const [releaseAvailable, setReleaseAvailable] = useState(false);
  return <>
    <div className="settings-brand">
      <NoctaneMark className="w-14 text-accent" />
      <div><h3>Noctane</h3><p className="text-sm text-fg-dim">Version {version}</p></div>
    </div>
    <section className="settings-card">
      <h3>Updates</h3>
      <SettingRow title="Check for updates" detail={<span role="status">{status || "Check for the latest stable version of Noctane."}</span>}>
        <Button disabled={busy} onClick={() => {
          setBusy(true);
          setStatus("");
          setReleaseAvailable(false);
          void settingsApi.checkUpdates().then((result) => {
            setReleaseAvailable(result.updateAvailable);
            setStatus(result.latest === null ? "No public stable release has been published." :
              result.updateAvailable ? `Noctane ${result.latest} is available.` : `Installed version ${result.installed} is up to date.`);
          }).catch((error) => setStatus(errorMessage(error))).finally(() => setBusy(false));
        }}>{busy ? "Checking…" : "Check now"}</Button>
      </SettingRow>
      {releaseAvailable && <Button onClick={() => void openUrl(RELEASES_PAGE).catch((error) => setStatus(errorMessage(error)))}>Open release page</Button>}
    </section>
    <section className="settings-card">
      <h3>Legal</h3>
      <UnavailableRow title="Terms of Service" detail="Noctane’s terms have not been published." />
      <SettingRow title="Open-source licenses" detail="View license notices for the projects used by Noctane.">
        <Button aria-expanded={licenses} aria-controls="noctane-licenses" onClick={() => setLicenses((open) => !open)}>{licenses ? "Hide licenses" : "View licenses"}</Button>
      </SettingRow>
      {licenses && <div id="noctane-licenses" className="settings-actions mt-1">
        {LICENSES.map(([name, url]) => <Button key={name} onClick={() => void openUrl(url).catch((error) => setStatus(errorMessage(error)))}>{name}<ExternalLink size={14} aria-hidden="true" /></Button>)}
      </div>}
    </section>
  </>;
}

function DiagnosticsControls() {
  const diagnostics = useNativePreference(settingsApi.diagnostics);
  const disabled = diagnostics.loading || diagnostics.saving || diagnostics.value == null;
  const current = diagnostics.value;
  return <section className="settings-card">
    <h3>Developer</h3>
    <NativeStatus {...diagnostics} />
    <SettingRow title="Developer mode" detail="Print detailed artwork diagnostics to the process console.">
      <Switch label="Developer mode" checked={current?.developerMode ?? false} disabled={disabled} onChange={(developerMode) => void diagnostics.save((value) => settingsApi.saveDiagnostics({ ...value, developerMode }))} />
    </SettingRow>
    <SettingRow title="Log level" detail="Choose errors only, regular diagnostics, or detailed diagnostics.">
      <select aria-label="Log level" className="app-input" value={current?.logLevel ?? "standard"} disabled={disabled} onChange={(e) => {
        const logLevel = e.target.value as NonNullable<typeof current>["logLevel"];
        void diagnostics.save((value) => settingsApi.saveDiagnostics({ ...value, logLevel }));
      }}><option value="errors">Errors</option><option value="standard">Standard</option><option value="verbose">Verbose</option></select>
    </SettingRow>
    <SettingRow title="Performance logging" detail="Record timing for playback and cache operations.">
      <Switch label="Performance logging" checked={current?.performanceLog ?? false} disabled={disabled} onChange={(performanceLog) => void diagnostics.save((value) => settingsApi.saveDiagnostics({ ...value, performanceLog }))} />
    </SettingRow>
    <SettingRow title="Artwork logging" detail="Record artwork loading and cache diagnostics.">
      <Switch label="Artwork logging" checked={current?.artworkLog ?? false} disabled={disabled} onChange={(artworkLog) => void diagnostics.save((value) => settingsApi.saveDiagnostics({ ...value, artworkLog }))} />
    </SettingRow>
  </section>;
}

function AdvancedPanel() {
  const resetPreferences = useSettingsStore((s) => s.resetPreferences);
  const overlay = useSettingsStore((s) => s.performanceOverlay);
  const accelerated = useSettingsStore((s) => s.hardwareAcceleration);
  const set = useSettingsStore((s) => s.setPreference);
  const audio = useNativePreference(settingsApi.audio);
  const engine = usePlayerStore((state) => state.engine);
  const disabled = audio.loading || audio.saving || audio.value == null || engine !== "mpv";
  const [buffer, setBuffer] = useState("");
  const [bufferError, setBufferError] = useState("");
  return <>
    <section className="settings-card">
      <h3>Performance</h3>
      <NativeStatus {...audio} />
      <SettingRow title="Hardware acceleration" detail="Use your graphics processor for background effects.">
        <Switch label="Hardware acceleration" checked={accelerated} onChange={(value) => set("hardwareAcceleration", value)} />
      </SettingRow>
      <SettingRow title="Audio buffer" detail="Set 20–2,000 ms. Applies the next time your audio device opens.">
        <form className="flex items-center gap-2" onSubmit={(event) => {
          event.preventDefault();
          const bufferMs = Number(buffer || audio.value?.bufferMs);
          if (!Number.isInteger(bufferMs) || bufferMs < 20 || bufferMs > 2000) {
            setBufferError("Enter a whole number between 20 and 2,000 ms.");
            return;
          }
          setBufferError("");
          void audio.save(async () => {
            const saved = await settingsApi.saveAudio({ bufferMs });
            setBuffer("");
            return saved;
          });
        }}>
          <input aria-label="Audio buffer (ms)" type="number" min="20" max="2000" step="1" className="app-input w-24 px-3 py-2" value={buffer || audio.value?.bufferMs || ""} onChange={(event) => setBuffer(event.target.value)} disabled={disabled} />
          <Button type="submit" disabled={disabled || !buffer}>Apply</Button>
        </form>
      </SettingRow>
      {bufferError && <p role="status" className="text-sm text-danger">{bufferError}</p>}
      <SettingRow title="Exclusive mode" detail="Request exclusive access if supported by your output driver. Crossfade requires shared output.">
        <Switch label="Exclusive mode" checked={audio.value?.exclusive ?? false} disabled={disabled} onChange={(exclusive) => void audio.save(() => settingsApi.saveAudio({ exclusive }))} />
      </SettingRow>
      <SettingRow title="Performance overlay" detail="Shows frame rate and the active audio engine.">
        <Switch label="Performance overlay" checked={overlay} onChange={(value) => set("performanceOverlay", value)} />
      </SettingRow>
    </section>
    <DiagnosticsControls />
    <section className="settings-card">
      <h3>Diagnostic files</h3>
      <ArtworkDebugSection />
      <ExportPlaybackDiagnostics />
    </section>
    <section className="settings-card">
      <SettingRow title="Reset appearance and background" detail="Restore the default appearance and permanently remove saved looks.">
        <Button variant="ghost" className="settings-danger" onClick={() => {
          if (window.confirm("Reset your appearance and delete saved looks?")) resetPreferences();
        }}><RotateCcw size={16} />Reset</Button>
      </SettingRow>
    </section>
  </>;
}

function DownloadsPanel() {
  const preferred = useSettingsStore((state) => state.downloadsFolder);
  const folder = useNativePreference(downloadDir);
  const [error, setError] = useState("");
  async function choose() {
    try {
      const path = await open({ directory: true, title: "Choose your downloads folder" });
      if (path) useSettingsStore.getState().setPreference("downloadsFolder", path);
      setError("");
    } catch (e) {
      setError(errorMessage(e));
    }
  }
  return <>
    <section className="settings-card">
      <h3>Downloaded music</h3>
      <p className="text-sm text-fg-dim">Downloads lists music imported from this folder. Changing folders leaves your files in place.</p>
      <div className="settings-inset settings-actions mt-4">
        <FolderOpen size={19} aria-hidden="true" className="text-accent" />
        <div className="min-w-0 flex-1">
          <p className="text-xs text-fg-faint">Current folder</p>
          <p className="select-text">{preferred ?? folder.value ?? "System Downloads"}</p>
        </div>
        <Button onClick={() => void choose()}>Choose folder</Button>
      </div>
      {preferred && <Button className="mt-2" variant="ghost" onClick={() => useSettingsStore.getState().setPreference("downloadsFolder", null)}>Use system folder</Button>}
      {!preferred && <NativeStatus {...folder} />}
      {error && <p role="alert" className="text-danger">{error}</p>}
    </section>
    <section className="settings-card">
      <h3>Listen offline</h3>
      <SettingRow title="Import local music" detail="Imported music is available offline while the files stay on this device. Streaming songs aren’t saved as downloads.">
        <ImportMusicButton />
      </SettingRow>
    </section>
  </>;
}

function StoragePanel() {
  return <><CacheSection /><ArtworkCacheSection /></>;
}

const PANELS: Record<string, () => JSX.Element> = {
  account: AccountPanel,
  general: GeneralPanel,
  appearance: AppearancePanel,
  background: () => <BackgroundStudio />,
  playback: PlaybackPanel,
  library: LibraryPanel,
  storage: StoragePanel,
  downloads: DownloadsPanel,
  notifications: NotificationsPanel,
  shortcuts: ShortcutsPanel,
  privacy: PrivacyPanel,
  advanced: AdvancedPanel,
  about: AboutPanel,
};

export function SettingsView() {
  const [providers, setProviders] = useState<ProviderInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<string>("account");
  const [tabQuery, setTabQuery] = useState("");

  const load = useCallback(() => {
    catalogApi
      .providers()
      .then((list) => {
        setProviders(list);
        setError(null);
      })
      .catch((e) => setError(errorMessage(e)));
  }, []);
  useEffect(() => { if (activeTab === "sources") load(); }, [activeTab, load]);

  const Panel = PANELS[activeTab];
  const activeLabel = SETTING_TABS.find((tab) => tab.id === activeTab)?.label ?? "Settings";
  const query = tabQuery.trim().toLowerCase();
  const visibleTabs = SETTING_TABS.filter(({ id, label, terms }) =>
    `${label} ${id} ${terms}`.toLowerCase().includes(query)
  );

  return (
    <div className="settings-page">
      <h1 className="app-page-heading">Settings</h1>
      <div className="settings-layout">
        {/* Settings category navigation */}
        <div className="settings-nav">
          <button type="button" className="settings-skip" onClick={() => document.getElementById("settings-heading")?.focus()}>
            Skip to settings panel
          </button>
          <label className="relative block">
            <Search aria-hidden="true" className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-fg-faint" />
            <input
              type="search"
              value={tabQuery}
              autoComplete="off"
              spellCheck={false}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing) return;
                if (event.key === "Enter" && visibleTabs.length === 1) setActiveTab(visibleTabs[0].id);
                if (event.key === "ArrowDown") {
                  event.preventDefault();
                  event.currentTarget.closest(".settings-nav")?.querySelector<HTMLButtonElement>("nav button")?.focus();
                }
              }}
              onChange={(event) => setTabQuery(event.target.value)}
              placeholder="Search settings"
              aria-label="Search settings"
              className="app-input w-full pl-9 pr-3"
            />
          </label>
          <nav aria-label="Settings" onKeyDown={(event) => {
            if (!(event.target instanceof HTMLButtonElement)) return;
            const target = event.key === "ArrowDown" ? event.target.nextElementSibling
              : event.key === "ArrowUp" ? event.target.previousElementSibling
              : event.key === "Home" ? event.currentTarget.firstElementChild
              : event.key === "End" ? event.currentTarget.lastElementChild : null;
            if (target instanceof HTMLButtonElement) {
              event.preventDefault();
              target.focus();
            }
          }}>
            {visibleTabs.map(({ id, label, icon: Icon }) => {
              const isActive = activeTab === id;
              return (
                <button
                  key={id}
                  type="button"
                  onClick={() => setActiveTab(id)}
                  aria-current={isActive ? "page" : undefined}
                  className="app-button-motion"
                >
                  <Icon size={16} aria-hidden="true" />
                  <span className="min-w-0 flex-1">{label}</span>
                </button>
              );
            })}
            {visibleTabs.length === 0 && <p role="status" className="px-2 py-3 text-sm text-fg-dim">No settings found.</p>}
          </nav>
        </div>

        {/* Content area */}
        <div key={activeTab} className="settings-content" role="region" aria-labelledby="settings-heading">
          <div className="settings-panel">
            <h2 id="settings-heading" tabIndex={-1} aria-live="polite">{activeLabel}</h2>
            {activeTab === "sources" && error && <div role="status" className="settings-actions text-danger">Couldn't read sources: {error}<Button onClick={load}>Retry</Button></div>}
            {!providers && !error && activeTab === "sources" && <p role="status" className="text-fg-dim">Loading…</p>}
            {activeTab === "sources" && <>
              {providers && <ul className="flex flex-col gap-3">
                {providers.filter((p) => p.id === "youtubemusic").map((provider) => <ProviderCard key={provider.id} provider={provider} onChanged={load} />)}
              </ul>}
              <DiscordRichPresenceCard />
              {providers?.some((p) => p.id !== "youtubemusic") && <>
                <h3>Other music services</h3>
                <ul className="flex flex-col gap-3">
                  {providers.filter((p) => p.id !== "youtubemusic").map((provider) => (
                    <ProviderCard key={provider.id} provider={provider} onChanged={load} />
                  ))}
                </ul>
              </>}
              <SettingRow title="Local files" detail="Listen to music stored on your device.">
                <Button onClick={() => navigate({ page: "library" })}>Open library</Button>
              </SettingRow>
            </>}
            {activeTab !== "sources" && Panel && <Panel />}
          </div>
        </div>
      </div>
    </div>
  );
}
