import { invoke } from "@tauri-apps/api/core";
import type { AuthCallbackProgress, SupabaseAuthResult, SupabaseStatusResponse } from "@/types/auth";

/** Supabase Auth commands, backed by the Rust backend. */
export const supabaseApi = {
  updateUser: (field: "displayName" | "username" | "email" | "password", value: string) =>
    invoke<SupabaseStatusResponse>("supabase_update_user", { change: { field, value } }),

  /** Create a new Supabase account with email and password. */
  signUp: (email: string, password: string, displayName?: string) =>
    invoke<SupabaseAuthResult>("supabase_sign_up", { email, password, ...(displayName ? { displayName } : {}) }),

  /** Sign in to Supabase with email and password. */
  signIn: (email: string, password: string) =>
    invoke<SupabaseAuthResult>("supabase_sign_in", { email, password }),

  signInWithDiscord: () => invoke<void>("supabase_sign_in_with_discord"),
  cancelDiscord: () => invoke<void>("supabase_cancel_discord"),
  authProgress: () => invoke<AuthCallbackProgress>("supabase_auth_progress"),

  /** Sign out and clear local credentials. */
  signOut: () => invoke<void>("supabase_sign_out"),

  /** Check Supabase connection status, refreshing the access token if needed. */
  status: () => invoke<SupabaseStatusResponse>("supabase_status"),
};
