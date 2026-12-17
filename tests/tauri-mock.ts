

import { test as base, expect } from '@playwright/test';

export const test = base.extend({
  tauri: async ({ page }, use) => {
    await page.addInitScript(() => {
      let callbackId = 0;
      const callbacks: Record<number, (event: unknown) => void> = {};

      const defaultDiscordSettings = {
        enabled: false,
        showTitle: true,
        showArtist: true,
        showAlbum: true,
        showArtwork: true,
        showNoctaneLogo: false,
        showTimestamps: true,
        showStatus: true,
      };

      const provider = {
        id: 'youtubemusic',
        name: 'YouTube Music',
        capabilities: {},
        state: 'availableWithoutAccount',
        enabled: true,
        statusMessage: '',
        credentials: [],
      };

      const responses: Record<string, unknown> = {
        get_tracks: [],
        get_artists: [],
        get_albums: [],
        get_playlists: [],
        get_liked_tracks: [],
        catalog_providers: [provider],

        cache_get_status: {
          usageBytes: 0,
          readyTrackCount: 0,
          limitBytes: 21474836480,
          unlimited: false,
          defaultLimitBytes: 21474836480,
        },

        artwork_cache_get_status: {
          usageBytes: 0,
          readyBlobCount: 0,
          readyEntryCount: 0,
          limitBytes: 2147483648,
          unlimited: false,
          defaultLimitBytes: 2147483648,
        },

        discord_get_settings: defaultDiscordSettings,
        discord_is_connected: false,
        discord_status: 'Disconnected',

        auth_google_status: {
          connected: false,
          googleId: null,
          email: null,
          name: null,
          picture: null,
          expiresAt: null,
        },

        supabase_status: {
          session_status: 'unauthenticated',
          user_id: null,
          email: null,
          name: null,
        },

        import_paths: {
          imported: 0,
          skipped: 0,
          errors: [],
        },
      };

      const internals = {
        invoke: async (command: string) => {
          if (command in responses) {
            return responses[command];
          }

          if (
            command.includes('plugin:dialog|open') ||
            command.includes('plugin:opener|open_url')
          ) {
            return null;
          }

          return null;
        },

        transformCallback: (callback: (event: unknown) => void) => {
          const id = ++callbackId;
          callbacks[id] = callback;
          return id;
        },

        unregisterCallback: (id: number) => {
          delete callbacks[id];
        },

        runCallback: (id: number, data: unknown) => {
          callbacks[id]?.(data);
        },

        convertFileSrc: (path: string) => path,

        metadata: {
          currentWindow: { label: 'main' },
          currentWebview: { label: 'main', windowLabel: 'main' },
          windows: [{ label: 'main' }],
          webviews: [{ label: 'main', windowLabel: 'main' }],
        },
      };

      Object.defineProperty(window, '__TAURI_INTERNALS__', {
        configurable: true,
        value: internals,
      });

      Object.defineProperty(window, '__TAURI_EVENT_PLUGIN_INTERNALS__', {
        configurable: true,
        value: {
          unregisterListener: () => {},
        },
      });
    });

    await use();
  },
});

export { expect };
