import { create } from "zustand";
import { supabaseApi } from "@/services/supabaseApi";
import { toast } from "@/services/toast";
import type { AccountProvider, SessionStatus, SupabaseStatusResponse } from "@/types/auth";
import { useNavigationStore } from "./navigationStore";
import { offerTasteSetup } from "./tasteStore";

const DISCORD_START = "noctane.discord-start";
let discordStart = 0;

interface AuthState {
  initialized: boolean;
  loading: boolean;
  session_status: SessionStatus;
  user: {
    userId: string;
    email: string;
    name: string | null;
    username?: string | null;
    avatarUrl?: string | null;
    provider?: AccountProvider | null;
    createdAt?: string | null;
  } | null;
  error: string | null;

  /** Restore the session from the backend. Safe to call multiple times. */
  initialize: () => Promise<void>;
  applyStatus: (status: SupabaseStatusResponse) => void;
  refreshStatus: () => Promise<void>;
  signUp: (email: string, password: string, name?: string) => Promise<void>;
  signIn: (email: string, password: string) => Promise<void>;
  signOut: () => Promise<void>;
  clearError: () => void;
  discordPendingUntil: number | null;
  discordError: string | null;
  discordWorking: boolean;
  syncAuthCallbacks: () => Promise<void>;
  signInWithDiscord: () => Promise<void>;
  cancelDiscord: () => Promise<void>;
}

const initialState = {
  initialized: false,
  loading: false,
  session_status: "not_configured" as SessionStatus,
  user: null,
  error: null,
  discordPendingUntil: null,
  discordError: null,
  discordWorking: false,
};

let restoreRequest: symbol | undefined;

export const useAuthStore = create<AuthState>((set, get) => ({
  ...initialState,

  applyStatus: (status) => {
    restoreRequest = undefined;
    set({
      initialized: true,
      loading: false,
      session_status: status.session_status,
      user: status.session_status === "authenticated_online" && status.user_id
        ? { userId: status.user_id, email: status.email ?? "", name: status.name, username: status.username, avatarUrl: status.avatar_url, provider: status.provider, createdAt: status.created_at }
        : null,
      error: null,
    });
  },

  refreshStatus: async () => {
    if (get().loading) return;

    const request = Symbol();
    restoreRequest = request;
    set({ loading: true, error: null });
    try {
      const status = await supabaseApi.status();
      if (restoreRequest === request) get().applyStatus(status);
    } catch (error) {
      if (restoreRequest !== request) return;
      restoreRequest = undefined;
      set({
        initialized: true,
        loading: false,
        session_status: "restore_failed",
        user: null,
        error: error instanceof Error ? error.message : String(error),
      });
    }
  },

  initialize: async () => {
    if (!get().initialized) await get().refreshStatus();
  },

  signUp: async (email, password, name) => {
    const { loading, discordPendingUntil, discordWorking, user } = get();
    if (loading || discordPendingUntil || discordWorking) return;

    set({ loading: true, error: null });
    try {
      const result = await supabaseApi.signUp(email, password, name);
      // A confirmed deep link can complete while the form is submitting.
      if (get().user !== user) return;
      offerTasteSetup(result.user_id);
      if (result.connected && result.profile) {
        get().applyStatus(result.profile);
        return;
      }
      set({
        loading: false,
        session_status: result.connected
          ? ("authenticated_online" as SessionStatus)
          : ("no_session" as SessionStatus),
        user: result.connected
          ? { userId: result.user_id, email: result.email, name: result.name ?? name ?? null }
          : null,
        error: null,
      });
    } catch (err) {
      if (get().user !== user) return;
      set({ loading: false, error: err instanceof Error ? err.message : String(err) });
    }
  },

  signIn: async (email, password) => {
    const { loading, discordPendingUntil, discordWorking } = get();
    if (loading || discordPendingUntil || discordWorking) return;

    set({ loading: true, error: null });
    try {
      const result = await supabaseApi.signIn(email, password);
      if (result.connected && result.profile) {
        get().applyStatus(result.profile);
        return;
      }
      set({
        loading: false,
        session_status: result.connected
          ? ("authenticated_online" as SessionStatus)
          : ("no_session" as SessionStatus),
        user: result.connected
          ? { userId: result.user_id, email: result.email, name: result.name ?? null }
          : null,
        error: null,
      });
    } catch (err) {
      set({ loading: false, error: err instanceof Error ? err.message : String(err) });
    }
  },

  signOut: async () => {
    const { loading } = get();
    if (loading) return;

    set({ loading: true, error: null });
    try {
      await supabaseApi.signOut();
      set({
        loading: false,
        session_status: "no_session" as SessionStatus,
        user: null,
        error: null,
      });
    } catch (err) {
      // A server-side logout failure can still leave the keyring empty.
      const error = err instanceof Error ? err.message : String(err);
      set({ loading: false });
      await get().refreshStatus();
      const statusError = get().error;
      set({ error: statusError ? `${error} Could not confirm local sign-out: ${statusError}` : error });
    }
  },

  syncAuthCallbacks: async () => {
    try {
      const progress = await supabaseApi.authProgress();
      if (!progress) return;
      set({ discordPendingUntil: progress.pending_until });
      if (progress.error) {
        set({ discordError: progress.error });
        const { history, index } = useNavigationStore.getState();
        if (history[index].page !== "auth") toast(progress.error, "error");
      }
      const email = progress.email_confirmation;
      if (email?.error) toast(email.error, "error");
      const session = email?.session ?? progress.session;
      if (session) {
        if (progress.session) set({ discordError: null });
        try { discordStart ||= Number(localStorage.getItem(DISCORD_START)); } catch { /* Session-only fallback. */ }
        if (email?.session || (discordStart && Date.parse(session.created_at ?? "") >= discordStart)) {
          offerTasteSetup(session.user_id);
        }
        discordStart = 0;
        try { localStorage.removeItem(DISCORD_START); } catch { /* Session-only fallback. */ }
        get().applyStatus(session);
        const { history, index, back } = useNavigationStore.getState();
        if (history[index].page === "auth") back();
        toast(email?.session ? "Email confirmed. You’re signed in." : "Signed in with Discord.", "success");
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      set({ discordError: message });
    }
  },

  signInWithDiscord: async () => {
    const { loading, discordWorking, discordPendingUntil } = get();
    if (loading || discordWorking || discordPendingUntil) return;
    set({ discordWorking: true, discordError: null });
    try {
      discordStart = Date.now();
      try { localStorage.setItem(DISCORD_START, String(discordStart)); } catch { /* Session-only fallback. */ }
      await supabaseApi.signInWithDiscord();
    } catch (error) {
      set({ discordError: error instanceof Error ? error.message : String(error) });
    } finally {
      await get().syncAuthCallbacks();
      set({ discordWorking: false });
    }
  },

  cancelDiscord: async () => {
    if (get().discordWorking) return;
    set({ discordWorking: true, discordError: null });
    try {
      await supabaseApi.cancelDiscord();
      await get().syncAuthCallbacks();
    } catch (error) {
      set({ discordError: error instanceof Error ? error.message : String(error) });
    } finally {
      set({ discordWorking: false });
    }
  },

  clearError: () => set({ error: null }),
}));
