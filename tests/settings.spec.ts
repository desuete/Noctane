import type { Page } from "@playwright/test";
import { test, expect } from "./tauri-mock";

async function installSettingsBackend(page: Page) {
  // Desktop-only commands are substituted here. Native persistence is exercised separately.
  await page.addInitScript(() => {
    queueMicrotask(() => {
      type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;
      const windowWithTauri = window as Window & { __TAURI_INTERNALS__: { invoke: Invoke } };
      const bridge = windowWithTauri.__TAURI_INTERNALS__;
      const invoke = bridge.invoke.bind(bridge);
      const windowDefaults = { startMinimized: false, showTray: false, closeAction: "quit", mediaKeys: false, globalShortcuts: false };
      const audioDefaults = { gapless: true, normalize: false, skipSilence: false, outputDevice: "auto", bufferMs: 200, exclusive: false, equalizer: "flat", crossfadeSeconds: 0, quality: "bestAvailable" };
      const diagnosticsDefaults = { performanceLog: true, artworkLog: true, developerMode: false, logLevel: "standard" };
      const bytesPerGiB = 1024 ** 3;
      const read = <T>(key: string, fallback: T): T => JSON.parse(sessionStorage.getItem("test-ipc." + key) ?? JSON.stringify(fallback));
      const save = <T>(key: string, value: T): T => {
        sessionStorage.setItem("test-ipc." + key, JSON.stringify(value));
        return value;
      };
      const desktop = () => ({ window: read("window", windowDefaults), autostart: read("autostart", false), shortcutsAvailable: true, errors: [] });
      const limitStatus = (artwork: boolean) => {
        const defaultLimitBytes = (artwork ? 2 : 20) * bytesPerGiB;
        const limitBytes = read(artwork ? "artwork-limit" : "audio-limit", defaultLimitBytes);
        return { usageBytes: 0, diskBytes: 0, limitBytes, defaultLimitBytes, unlimited: limitBytes === null, readyEntryCount: 0, readyTrackCount: 0, readyBlobCount: 0 };
      };
      // The fixture uses a non-writable invoke property.
      Object.defineProperty(window, "__TAURI_INTERNALS__", {
        ...Object.getOwnPropertyDescriptor(window, "__TAURI_INTERNALS__"),
        value: { ...bridge, invoke: async (command: string, args: Record<string, any> = {}) => {
          if (sessionStorage.getItem("fail-ipc") === command) throw "Test backend is unavailable";
          switch (command) {
            case "plugin:event|listen": return 1;
            case "catalog_home": return { data: { sections: [], providers: [] }, stale: false, fetchedAt: 0 };
            case "player_available": return true;
            case "player_prepare": return 1;
            case "catalog_set_provider_setting": return save("autoplay", args.value);
            case "catalog_get_provider_setting": return read("autoplay", null);
            case "settings_desktop": return desktop();
            case "settings_set_window": save("window", { ...read("window", windowDefaults), ...args.patch }); return desktop();
            case "settings_set_autostart": return save("autostart", args.enabled);
            case "player_audio_capabilities": return { crossfade: true, youtubeDataSaver: read("quality-available", true) };
            case "settings_audio": return read("audio", audioDefaults);
            case "settings_audio_devices": return [{ name: "test/speakers", description: "Test speakers" }];
            case "settings_set_audio": return save("audio", { ...read("audio", audioDefaults), ...args.patch });
            case "settings_diagnostics": return read("diagnostics", diagnosticsDefaults);
            case "settings_set_diagnostics": return save("diagnostics", args.settings);
            case "settings_library_folders": return read("folders", null);
            case "settings_set_library_folders": return save("folders", args.paths);
            case "plugin:path|resolve_directory": return "/home/listener/Downloads";
            case "plugin:dialog|open": return args.options.multiple ? ["/music/new"] : "/music/offline";
            case "import_paths": return { found: 1, added: 1, skipped: 0, failed: [], warnings: [], durationMs: 120 };
            case "cache_get_status": return limitStatus(false);
            case "artwork_cache_get_status": return limitStatus(true);
            case "cache_set_limit": save("audio-limit", args.request.unlimited ? null : args.request.bytes); return limitStatus(false);
            case "artwork_cache_set_limit": save("artwork-limit", args.request.unlimited ? null : args.request.bytes); return limitStatus(true);
            case "cache_enforce_limit": case "artwork_cache_enforce_limit": return { entriesEvicted: 0, usageBytesAfter: 0 };
            case "cache_clear": case "artwork_cache_clear": return { entriesRemoved: 2, bytesRemoved: 100, entriesProtected: 0, entriesFailed: 0 };
            case "discord_get_settings": return read("discord", null) ?? invoke(command);
            case "discord_set_settings": return save("discord", args.settings);
            case "settings_check_updates": return { installed: "0.1.0", latest: null, updateAvailable: false };
            case "perf_log_export": return "/logs/diagnostics.txt";
            case "artwork_log_open": return "/logs/artwork.log";
            case "supabase_status": return { session_status: read("auth-unconfigured", false) ? "not_configured" : "no_session" };
            case "supabase_sign_in": return { connected: true, user_id: "test-account", email: args.email, name: "Test listener" };
            case "auth_google_connect": return { attemptId: "test-attempt" };
            case "auth_google_callback": return { connected: true, name: "Test listener", email: "listener@example.test" };
            case "catalog_set_enabled": return save("provider-enabled", args.enabled);
            case "catalog_providers": {
              const providers = await invoke(command) as { enabled: boolean }[];
              return providers.map((provider) => ({ ...provider, enabled: read("provider-enabled", true) }));
            }
            default: return invoke(command, args);
          }
        }},
      });
    });
  });
}

async function settings(page: Page, tab: string) {
  await page.getByRole("button", { name: "Open settings" }).click();
  await section(page, tab);
}

async function section(page: Page, tab: string) {
  await page.getByRole("navigation", { name: "Settings", exact: true })
    .getByRole("button", { name: tab, exact: true }).click();
}

async function changeRange(page: Page, label: string) {
  const range = page.getByRole("slider", { name: label, exact: true });
  const original = await range.inputValue();
  await range.press(Number(original) <= 0.1 ? "ArrowRight" : "ArrowLeft");
  await expect(range).not.toHaveValue(original);
  return range.inputValue();
}

test.beforeEach(async ({ page, tauri }) => {
  await installSettingsBackend(page);
  await page.goto("/");
  await expect(page.getByRole("button", { name: "Open settings" })).toBeVisible();
});

test("appearance and background apply and restore across reload", async ({ page }) => {
  await settings(page, "Appearance");
  const theme = page.getByLabel("Color mode");
  await theme.selectOption("light");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await page.emulateMedia({ colorScheme: "dark" });
  await theme.selectOption("system");
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  await page.emulateMedia({ colorScheme: "light" });
  await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  await page.getByRole("button", { name: "Blue accent" }).click();
  await page.getByLabel("Density").selectOption("compact");
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  await page.getByRole("switch", { name: "Ambient glow" }).click();
  await expect(page.locator(".workspace-ambience canvas")).toHaveCount(0);
  await page.getByRole("switch", { name: "Ambient glow" }).click();
  await page.getByRole("switch", { name: "Interface sounds" }).click();
  await page.getByRole("switch", { name: "Reduce motion" }).click();
  const blur = await changeRange(page, "Glass blur");
  const opacity = await changeRange(page, "Glass opacity");
  await section(page, "Personalization");
  await page.getByRole("button", { name: /Plain/ }).click();
  await expect(page.locator(".workspace-ambience canvas")).toHaveCount(0);
  await page.getByRole("button", { name: /Custom Use/ }).click();
  for (const n of [1, 2, 3]) await page.getByLabel(`Color ${n}`).fill("#307fc2");
  const ranges = ["Motion speed", "Brightness", "Film grain", "Vignette", "Saturation", "Hue shift"];
  for (const label of ranges) {
    const range = page.getByRole("slider", { name: new RegExp(label) });
    await range.fill("62");
    await expect(range).toHaveValue("62");
  }
  await page.getByPlaceholder("Name this look").fill("Test look");
  await page.getByRole("button", { name: "Save this look" }).click();
  await page.getByRole("slider", { name: /Film grain/ }).fill("40");
  await page.getByRole("button", { name: "Test look" }).click();
  await expect(page.getByRole("slider", { name: /Film grain/ })).toHaveValue("62");
  await page.reload();
  await settings(page, "Appearance");
  await expect(theme).toHaveValue("system");
  await expect(page.getByRole("button", { name: "Blue accent" })).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByRole("switch", { name: "Interface sounds" })).toBeChecked();
  await expect(page.locator("html")).toHaveAttribute("data-reduce-motion");
  await expect(page.getByLabel("Glass blur")).toHaveValue(blur);
  await expect(page.getByLabel("Glass opacity")).toHaveValue(opacity);
  await section(page, "Personalization");
  for (const n of [1, 2, 3]) await expect(page.getByLabel(`Color ${n}`)).toHaveValue("#307fc2");
  for (const label of ranges) await expect(page.getByRole("slider", { name: new RegExp(label) })).toHaveValue("62");
});

test("desktop and shortcut settings share a native snapshot and restore", async ({ page }) => {
  await settings(page, "General");
  await page.getByLabel("Decimal mark").selectOption("comma");
  await page.getByLabel("Open on").selectOption("library");
  for (const name of ["Launch when I sign in", "Start minimised", "Show tray icon"]) {
    const control = page.getByRole("switch", { name });
    await control.click();
    await expect(control).toBeChecked();
  }
  await page.getByLabel("When I close the window").selectOption("tray");
  await expect(page.getByLabel("When I close the window")).toHaveValue("tray");
  await section(page, "Shortcuts");
  for (const name of ["Use media keys", "Global shortcuts"]) {
    const control = page.getByRole("switch", { name });
    await control.click();
    await expect(control).toBeChecked();
  }
  await page.reload();
  await expect(page.getByRole("button", { name: "Your Library" })).toHaveAttribute("aria-current", "page");
  await settings(page, "General");
  await expect(page.getByLabel("When I close the window")).toHaveValue("tray");
  await expect(page.getByLabel("Decimal mark")).toHaveValue("comma");
  await page.getByRole("switch", { name: "Show tray icon" }).click();
  await expect(page.getByLabel("When I close the window")).toHaveValue("minimize");
  await section(page, "Shortcuts");
  await expect(page.getByRole("switch", { name: "Global shortcuts" })).toBeChecked();
});

test("crossfade duration and streaming quality save, reload, and handle failed writes", async ({ page }) => {
  await settings(page, "Playback");
  const crossfade = page.getByRole("switch", { name: "Crossfade", exact: true });
  const duration = page.getByLabel("Crossfade duration");
  const quality = page.getByLabel("YouTube Music audio quality");
  await expect(duration).toBeDisabled();
  await crossfade.click();
  await expect(duration).toHaveValue("4");
  await duration.selectOption("8");
  await quality.selectOption("dataSaver");
  await expect(page.getByText("Requests the lowest available audio-only format for new plays.")).toBeVisible();

  await page.reload();
  await settings(page, "Playback");
  await expect(crossfade).toBeChecked();
  await expect(duration).toHaveValue("8");
  await expect(quality).toHaveValue("dataSaver");
  await page.evaluate(() => sessionStorage.setItem("fail-ipc", "settings_set_audio"));
  await duration.selectOption("12");
  await expect(page.getByText("Test backend is unavailable")).toBeVisible();
  await expect(duration).toHaveValue("8");

  await page.evaluate(() => {
    sessionStorage.removeItem("fail-ipc");
    sessionStorage.setItem("test-ipc.quality-available", "false");
  });
  await page.reload();
  await settings(page, "Playback");
  await expect(quality.getByRole("option", { name: "Data saver (unavailable)" })).toBeDisabled();
  await quality.selectOption("bestAvailable");
  await crossfade.click();
  await expect(crossfade).not.toBeChecked();
  await expect(duration).toHaveValue("0");
});

test("playback and diagnostics settings preserve accepted changes and report failed ones", async ({ page }) => {
  await settings(page, "Playback");
  const volume = await changeRange(page, "Output volume");
  for (const name of ["Gapless playback", "Normalize volume", "Skip silence", "Autoplay similar music"]) {
    const control = page.getByRole("switch", { name });
    const wasChecked = await control.getAttribute("aria-checked");
    await control.click();
    await expect(control).toHaveAttribute("aria-checked", wasChecked === "true" ? "false" : "true");
  }
  await page.getByLabel("Output device").selectOption("test/speakers");
  await expect(page.getByLabel("Output device")).toHaveValue("test/speakers");
  await page.getByLabel("Equalizer").selectOption("bass");
  await expect(page.getByLabel("Equalizer")).toHaveValue("bass");
  await section(page, "Advanced");
  await page.getByLabel("Audio buffer (ms)").fill("150");
  await page.getByRole("button", { name: "Apply", exact: true }).click();
  await expect(page.getByLabel("Audio buffer (ms)")).toHaveValue("150");
  await page.getByRole("switch", { name: "Exclusive mode" }).click();
  for (const name of ["Hardware acceleration", "Performance overlay", "Developer mode", "Performance logging", "Artwork logging"]) {
    const control = page.getByRole("switch", { name });
    const checked = await control.getAttribute("aria-checked");
    await control.click();
    await expect(control).toHaveAttribute("aria-checked", checked === "true" ? "false" : "true");
  }
  await expect(page.getByLabel("Performance overlay", { exact: true }).last()).toBeVisible();
  await page.getByLabel("Log level").selectOption("errors");
  await expect(page.getByLabel("Log level")).toHaveValue("errors");
  await page.getByRole("button", { name: "Open Artwork Debug Log" }).click();
  await expect(page.getByText("/logs/artwork.log", { exact: false })).toBeVisible();
  await page.getByRole("button", { name: "Export Diagnostics" }).click();
  await expect(page.getByText("/logs/diagnostics.txt", { exact: false })).toBeVisible();
  await page.evaluate(() => sessionStorage.setItem("fail-ipc", "settings_set_diagnostics"));
  await page.getByLabel("Log level").selectOption("verbose");
  await expect(page.getByText("Test backend is unavailable")).toBeVisible();
  await expect(page.getByLabel("Log level")).toHaveValue("errors");
  await page.reload();
  await settings(page, "Playback");
  await expect(page.getByLabel("Output volume")).toHaveValue(volume);
  await expect(page.getByLabel("Equalizer")).toHaveValue("bass");
  await expect(page.getByRole("switch", { name: "Autoplay similar music" })).not.toBeChecked();
});

test("folder, cache and provider failures stay visible without false success", async ({ page }) => {
  await settings(page, "Library");
  await page.getByRole("button", { name: "Add folder" }).click();
  await expect(page.getByText("/music/new", { exact: true })).toBeVisible();
  await expect(page.getByText(/1 added/)).toBeVisible();
  await page.getByRole("button", { name: "Rescan", exact: true }).click();
  await expect(page.getByText(/1 added/)).toBeVisible();
  await page.getByRole("button", { name: "Remove", exact: true }).click();
  await expect(page.getByText("No folders selected.")).toBeVisible();
  await section(page, "Cache");
  await expect(page.getByText("0 ready cached tracks")).toHaveCount(1);
  await expect(page.getByText("0 entries · 0 blobs")).toBeVisible();
  await expect(page.getByRole("progressbar", { name: "Audio cache usage" })).toHaveAttribute("max", String(20 * 1024 ** 3));
  const limits = page.getByRole("spinbutton", { name: "Cache limit (GB)" });
  await limits.first().fill("0");
  await page.getByRole("button", { name: "Apply limit" }).first().click();
  await expect(page.getByText(/greater than 0 GB/)).toBeVisible();
  await limits.first().fill("3");
  await page.evaluate(() => sessionStorage.setItem("fail-ipc", "cache_enforce_limit"));
  await page.getByRole("button", { name: "Apply limit" }).first().click();
  await expect(page.getByText("Limit saved. Enforcement failed: Test backend is unavailable")).toBeVisible();
  await page.getByLabel("Unlimited", { exact: true }).last().check();
  await page.getByRole("button", { name: "Apply limit" }).last().click();
  await expect(page.getByText(/Artwork cache set to Unlimited/)).toBeVisible();
  await expect(page.getByRole("progressbar", { name: "Artwork cache usage" })).toHaveCount(0);
  page.once("dialog", dialog => dialog.accept());
  await page.getByRole("button", { name: "Clear artwork cache" }).click();
  await expect(page.getByText(/Removed 2 entries/)).toBeVisible();
  await section(page, "Integrations");
  await page.getByRole("switch", { name: "Turn off YouTube Music" }).click();
  await expect(page.getByRole("switch", { name: "Turn on YouTube Music" })).not.toBeChecked();
  await page.evaluate(() => sessionStorage.setItem("fail-ipc", "catalog_set_enabled"));
  await page.getByRole("switch", { name: "Turn on YouTube Music" }).click();
  await expect(page.getByText("Test backend is unavailable")).toBeVisible();
  await expect(page.getByRole("switch", { name: "Turn on YouTube Music" })).not.toBeChecked();
});

test("account, notifications, privacy and about distinguish active settings from unavailable services", async ({ page }) => {
  await settings(page, "Account");
  await expect(page.getByRole("button", { name: "Change email" })).toBeDisabled();
  await expect(page.getByLabel("Supabase project URL")).toHaveCount(0);
  await expect(page.getByLabel("Supabase publishable or anon key")).toHaveCount(0);
  await page.getByRole("button", { name: "Connect Google Account" }).click();
  await page.getByRole("button", { name: "I've signed in" }).click();
  await expect(page.getByText("listener@example.test")).toBeVisible();
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await page.getByRole("button", { name: "Log in", exact: true }).first().click();
  await page.getByLabel("Email or username").fill("account@example.test");
  await page.getByLabel("Password", { exact: true }).fill("test-password");
  await page.getByRole("button", { name: "Log in", exact: true }).last().click();
  await expect(page.getByRole("button", { name: "View profile" })).toBeVisible();
  await section(page, "Notifications");
  for (const name of ["Track change notifications", "Playlist updates", "Do not disturb when fullscreen"]) {
    const control = page.getByRole("switch", { name });
    const checked = await control.getAttribute("aria-checked");
    await control.click();
    await expect(control).toHaveAttribute("aria-checked", checked === "true" ? "false" : "true");
  }
  await expect(page.getByText(/release alerts aren’t available/)).toBeVisible();
  await section(page, "Privacy");
  await page.getByRole("switch", { name: "Share what I’m listening to" }).click();
  await page.getByRole("switch", { name: "Private session" }).click();
  await expect(page.getByRole("switch", { name: "Send anonymous usage data" })).toBeDisabled();
  page.once("dialog", dialog => dialog.accept());
  await page.getByRole("button", { name: "Clear history" }).click();
  await expect(page.getByText("Recently Played cleared.")).toBeVisible();
  await section(page, "Integrations");
  await expect(page.getByText("Listening activity is private.")).toBeVisible();
  await page.getByRole("switch", { name: "Enable Discord Rich Presence" }).click();
  await page.getByLabel("Display mode").selectOption("custom_text");
  await page.getByLabel("Custom details").fill("A custom detail");
  await page.getByLabel("Custom state").fill("A custom state");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByText("Discord Rich Presence settings saved.")).toBeVisible();
  await section(page, "About");
  await expect(page.getByText(/0\.1\.0/)).toBeVisible();
  await page.getByRole("button", { name: "Check now" }).click();
  await expect(page.getByText("No public stable release has been published.")).toBeVisible();
  await page.getByRole("button", { name: "View licenses" }).click();
  await expect(page.getByRole("button", { name: "SQLite", exact: true })).toBeVisible();
  await page.reload();
  await settings(page, "Integrations");
  await expect(page.getByLabel("Custom details")).toHaveValue("A custom detail");
  await section(page, "Notifications");
  await expect(page.getByRole("switch", { name: "Track change notifications" })).toBeChecked();
  await section(page, "Privacy");
  await expect(page.getByRole("switch", { name: "Private session" })).toBeChecked();
});

test("an unconfigured development build explains why account sign-in is unavailable", async ({ page }) => {
  await page.evaluate(() => sessionStorage.setItem("test-ipc.auth-unconfigured", "true"));
  await page.reload();
  await settings(page, "Account");
  await page.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(page.getByText("Account sign-in is unavailable in this build. You can still use Noctane locally.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Continue with Discord" })).toBeDisabled();
});

test("settings search and keyboard navigation reach every category at the minimum window size", async ({ page }) => {
  await page.setViewportSize({ width: 960, height: 640 });
  await settings(page, "Account");
  const search = page.getByRole("searchbox", { name: "Search settings" });
  const nav = page.getByRole("navigation", { name: "Settings", exact: true });
  const tabs = nav.getByRole("button");
  await search.fill("unknown category");
  await expect(nav.getByText("No settings found.")).toBeVisible();
  await search.fill("crossfade");
  await expect(tabs).toHaveText(["Playback"]);
  await search.fill("discord");
  await search.press("Enter");
  await expect(page.getByRole("heading", { name: "Integrations" })).toBeVisible();
  await search.fill("");
  await expect(tabs).toHaveCount(14);
  await search.press("ArrowDown");
  for (const [index, title] of (await tabs.allTextContents()).entries()) {
    if (index) await page.keyboard.press("ArrowDown");
    const button = tabs.nth(index);
    await expect(button).toBeFocused();
    await expect(button).toBeInViewport({ ratio: 1 });
    await expect(button).toHaveCSS("outline-style", "solid");
    await page.keyboard.press("Enter");
    await expect(button).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("heading", { level: 2, name: title, exact: true })).toBeVisible();
    const content = page.locator(".settings-content");
    expect(await content.evaluate((el) => el.scrollWidth <= el.clientWidth && el.scrollTop === 0)).toBe(true);
  }
  await expect(search).toBeInViewport();
  await page.keyboard.press("Home");
  await expect(tabs.first()).toBeFocused();
});

test("downloads folder restores, supports local import and can return to the system folder", async ({ page }) => {
  await settings(page, "Downloads");
  await page.getByRole("button", { name: "Choose folder" }).click();
  await expect(page.getByText("/music/offline")).toBeVisible();
  await page.reload();
  await settings(page, "Downloads");
  await expect(page.getByText("/music/offline")).toBeVisible();
  await page.getByRole("button", { name: "Use system folder" }).click();
  await expect(page.getByText("/home/listener/Downloads")).toBeVisible();
  await page.getByRole("region", { name: "Downloads" }).getByRole("button", { name: "Import Music" }).click();
  await page.getByRole("button", { name: "Select folders" }).click();
  await expect(page.getByText(/Import finished in/)).toBeVisible();
});

test("audio cache clearing requires confirmation and integration actions report their results", async ({ page }) => {
  await settings(page, "Cache");
  const clear = page.getByRole("button", { name: "Clear cache", exact: true });
  page.once("dialog", dialog => dialog.dismiss());
  await clear.click();
  await expect(page.getByText(/Cleared 2 entries/)).toHaveCount(0);
  page.once("dialog", dialog => dialog.accept());
  await clear.click();
  await expect(page.getByText(/Cleared 2 entries/)).toBeVisible();
  await page.getByRole("button", { name: "Enforce limit" }).first().click();
  await expect(page.getByText("Cache is within the configured limit.")).toBeVisible();
  await section(page, "Integrations");
  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText("Connection works.")).toBeVisible();
  await page.getByRole("switch", { name: "Enable Discord Rich Presence" }).click();
  await page.getByLabel("Show album").uncheck();
  await page.getByRole("button", { name: "Save and apply" }).click();
  await expect(page.getByText("Discord Rich Presence settings saved.")).toBeVisible();
  await page.getByRole("button", { name: "Clear presence" }).click();
  await expect(page.getByText("Discord presence cleared.")).toBeVisible();
  await page.reload();
  await settings(page, "Integrations");
  await expect(page.getByLabel("Show album")).not.toBeChecked();
});
