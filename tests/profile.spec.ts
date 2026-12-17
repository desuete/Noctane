import type { Page } from "@playwright/test";
import { test, expect } from "./tauri-mock";

const avatarUrl = "https://cdn.discordapp.com/avatars/fixture/avatar.png";

async function openProfile(page: Page, provider: "discord" | "email") {
  await page.addInitScript(({ provider, avatarUrl }) => {
    queueMicrotask(() => {
      const windowWithTauri = window as Window & { __TAURI_INTERNALS__: {
        invoke: (command: string, args?: unknown) => Promise<unknown>;
      } };
      const bridge = windowWithTauri.__TAURI_INTERNALS__;
      let account = {
        session_status: "authenticated_online",
        user_id: "fixture-private-user-id",
        email: provider === "discord" ? "mara@example.test" : "listener@example.test",
        name: provider === "discord" ? "Mara Vale" : null,
        username: provider === "discord" ? "maravale" : null,
        avatar_url: avatarUrl,
        provider,
        created_at: provider === "discord" ? "2023-08-15T12:00:00Z" : null,
      };
      Object.defineProperty(window, "__TAURI_INTERNALS__", {
        ...Object.getOwnPropertyDescriptor(window, "__TAURI_INTERNALS__"),
        value: { ...bridge, invoke: async (command: string, args?: { change: { field: string; value: string } }) => {
          if (command === "supabase_status") return account;
          if (command === "supabase_sign_out") {
            account = { ...account, session_status: "no_session" };
            return;
          }
          if (command === "supabase_update_user") {
            const change = args?.change;
            if (change?.field === "displayName") account = { ...account, name: change.value };
            if (change?.field === "password" && provider !== "email") throw new Error("Unexpected password update");
            return account;
          }
          return bridge.invoke(command, args);
        }},
      });
    });
  }, { provider, avatarUrl: provider === "discord" ? avatarUrl : null });
  await page.goto("/");
  await page.getByRole("button", { name: "Profile menu" }).click();
  await page.getByRole("button", { name: "Profile", exact: true }).click();
}

test("Discord profile uses its avatar and identity and supports editing the display name", async ({ page, tauri }, testInfo) => {
  await page.setViewportSize({ width: 1360, height: 880 });
  await page.route(avatarUrl, (route) => route.fulfill({ path: "public/artwork/midnight-ridges.webp", contentType: "image/webp" }));
  await openProfile(page, "discord");
  await expect(page.getByRole("heading", { name: "Mara Vale" })).toBeVisible();
  await expect(page.getByText("@maravale", { exact: true })).toBeVisible();
  await expect(page.getByText("Discord", { exact: true })).toBeVisible();
  await expect(page.getByText("mara@example.test", { exact: true })).toBeVisible();
  await expect(page.locator("time")).toHaveAttribute("datetime", "2023-08-15T12:00:00Z");
  await expect(page.getByText("fixture-private-user-id")).toHaveCount(0);
  await expect.poll(() => page.locator(".account-avatar img").evaluate((image: HTMLImageElement) => image.naturalWidth)).toBeGreaterThan(0);
  await page.screenshot({ path: testInfo.outputPath("discord-profile.png") });

  await page.getByRole("button", { name: "Account settings" }).click();
  await expect(page.getByRole("button", { name: "Change password" })).toHaveCount(0);
  await expect(page.locator(".account-avatar img")).toBeVisible();
  await page.getByRole("button", { name: "Edit display name" }).click();
  await page.getByLabel("New display name").fill("Mara Night");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByText("Account change saved.")).toBeVisible();
  await page.getByRole("button", { name: "View profile" }).click();
  await expect(page.getByRole("heading", { name: "Mara Night" })).toBeVisible();

  await page.unroute(avatarUrl);
  await page.route(avatarUrl, (route) => route.abort());
  await page.reload();
  await page.getByRole("button", { name: "Profile menu" }).click();
  await page.getByRole("button", { name: "Profile", exact: true }).click();
  await expect(page.locator(".account-avatar img")).toHaveCount(0);
  await expect(page.locator(".account-avatar svg")).toBeVisible();
});

test("email profile falls back cleanly and exposes password change and sign-out", async ({ page, tauri }, testInfo) => {
  await page.setViewportSize({ width: 820, height: 760 });
  await openProfile(page, "email");
  await expect(page.getByRole("heading", { name: "listener@example.test" })).toBeVisible();
  await expect(page.getByText("listener@example.test", { exact: true })).toHaveCount(1);
  await expect(page.getByText("Email", { exact: true })).toBeVisible();
  await expect(page.locator(".account-avatar svg")).toBeVisible();
  await expect(page.locator(".account-avatar img, time")).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("email-profile-compact.png") });

  await page.getByRole("button", { name: "Account settings" }).click();
  await expect(page.locator(".settings-account").evaluate((region) => region.scrollWidth <= region.clientWidth)).resolves.toBe(true);
  await page.screenshot({ path: testInfo.outputPath("email-account-settings.png") });
  await page.getByRole("button", { name: "Change password" }).click();
  await page.getByLabel("New password").fill("fixture-password");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByText("Account change saved.")).toBeVisible();
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.getByRole("button", { name: "Sign in", exact: true })).toBeVisible();
});
