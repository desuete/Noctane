import { describe, it, expect, vi, beforeEach } from "vitest";
import { useAuthStore } from "@/store/authStore";
import { supabaseApi } from "@/services/supabaseApi";
import {
  SupabaseAuthResult,
  SupabaseStatusResponse,
  isAuthenticatedOnline,
  isStoredSessionOffline,
} from "@/types/auth";

vi.mock("@/services/supabaseApi", () => ({
  supabaseApi: {
    signUp: vi.fn(),
    signIn: vi.fn(),
    signOut: vi.fn(),
    status: vi.fn(),
    signInWithDiscord: vi.fn(),
    authProgress: vi.fn(),
    cancelDiscord: vi.fn(),
  },
}));

const mockedSupabaseApi = vi.mocked(supabaseApi);

function resetStore() {
  useAuthStore.setState({
    initialized: false,
    loading: false,
    discordWorking: false,
    discordPendingUntil: null,
    discordError: null,
    session_status: "not_configured",
    user: null,
    error: null,
  });
}

beforeEach(() => {
  vi.resetAllMocks();
  resetStore();
});

describe("authStore initialization", () => {
  it("restores session from supabase_status on initialize", async () => {
    mockedSupabaseApi.status.mockResolvedValue({
      session_status: "authenticated_online",
      user_id: "user-123",
      email: "user@example.com",
      name: "Test User",
      expires_at: 1700000000,
    });

    await useAuthStore.getState().initialize();

    expect(mockedSupabaseApi.status).toHaveBeenCalledTimes(1);
    const { session_status, user, initialized } = useAuthStore.getState();
    expect(session_status).toBe("authenticated_online");
    expect(isAuthenticatedOnline(session_status)).toBe(true);
    expect(initialized).toBe(true);
    expect(user).toEqual({ userId: "user-123", email: "user@example.com", name: "Test User" });
  });

  it("reports a keyring error without classifying the session as missing", async () => {
    mockedSupabaseApi.status.mockRejectedValue(new Error("System keyring is unavailable"));

    await useAuthStore.getState().initialize();

    const { session_status, user, initialized, error } = useAuthStore.getState();
    expect(session_status).toBe("restore_failed");
    expect(initialized).toBe(true);
    expect(user).toBeNull();
    expect(error).toBe("System keyring is unavailable");
  });

  it("restores a saved offline session when a later status check succeeds", async () => {
    mockedSupabaseApi.status.mockResolvedValueOnce({
      session_status: "stored_session_offline", user_id: null, email: null, name: null, expires_at: null,
    }).mockResolvedValueOnce({
      session_status: "authenticated_online", user_id: "restored", email: "fixture@example.test",
      name: "Listener", expires_at: 1700000000,
    });
    await useAuthStore.getState().initialize();
    expect(isStoredSessionOffline(useAuthStore.getState().session_status)).toBe(true);
    expect(useAuthStore.getState().user).toBeNull();

    await useAuthStore.getState().refreshStatus();
    expect(useAuthStore.getState().user?.userId).toBe("restored");
  });

  it("ignores an older NoSession result after Discord sign-in completes", async () => {
    let finish!: (status: SupabaseStatusResponse) => void;
    mockedSupabaseApi.status.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
    const restore = useAuthStore.getState().initialize();
    mockedSupabaseApi.authProgress.mockResolvedValue({
      pending_until: null, error: null, session: {
        session_status: "authenticated_online", user_id: "discord-user", email: "fixture@example.test",
        name: "Listener", expires_at: 1700000000,
      },
    });
    await useAuthStore.getState().syncAuthCallbacks();
    finish({ session_status: "no_session", user_id: null, email: null, name: null, expires_at: null });
    await restore;
    expect(useAuthStore.getState().user?.userId).toBe("discord-user");
    expect(useAuthStore.getState().loading).toBe(false);
  });

  it("does not re-initialize when already initialized", async () => {
    mockedSupabaseApi.status.mockResolvedValue({
      session_status: "no_session",
      user_id: null,
      email: null,
      name: null,
      expires_at: null,
    });

    await useAuthStore.getState().initialize();
    await useAuthStore.getState().initialize();

    expect(mockedSupabaseApi.status).toHaveBeenCalledTimes(1);
  });

  it("does not start a second initialization while one is in progress", async () => {
    let resolveStatus: (val: SupabaseStatusResponse) => void = () => {};
    const statusPromise = new Promise<SupabaseStatusResponse>((resolve) => {
      resolveStatus = resolve;
    });
    mockedSupabaseApi.status.mockReturnValue(statusPromise);

    const p1 = useAuthStore.getState().initialize();
    const p2 = useAuthStore.getState().initialize();

    resolveStatus({
      session_status: "no_session",
      user_id: null,
      email: null,
      name: null,
      expires_at: null,
    });

    await p1;
    await p2;

    expect(mockedSupabaseApi.status).toHaveBeenCalledTimes(1);
  });

  it("clears error with clearError", async () => {
    mockedSupabaseApi.status.mockRejectedValue(new Error("Boom"));

    await useAuthStore.getState().initialize();
    expect(useAuthStore.getState().error).toBe("Boom");

    useAuthStore.getState().clearError();
    expect(useAuthStore.getState().error).toBeNull();
  });
});

describe("authStore sign-in", () => {
  it("signs in successfully and sets authenticated state", async () => {
    const result: SupabaseAuthResult = {
      connected: true,
      user_id: "user-123",
      email: "user@example.com",
      name: "Test User",
    };
    mockedSupabaseApi.signIn.mockResolvedValue(result);

    await useAuthStore.getState().signIn("user@example.com", "password123");

    expect(mockedSupabaseApi.signIn).toHaveBeenCalledWith("user@example.com", "password123");
    const { session_status, user, error, loading } = useAuthStore.getState();
    expect(isAuthenticatedOnline(session_status)).toBe(true);
    expect(user).toEqual({ userId: "user-123", email: "user@example.com", name: "Test User" });
    expect(error).toBeNull();
    expect(loading).toBe(false);
  });

  it("sign-in failure sets error and unauthenticated state", async () => {
    mockedSupabaseApi.signIn.mockRejectedValue(new Error("Invalid login credentials"));

    await useAuthStore.getState().signIn("user@example.com", "wrong");

    const { session_status, user, error, loading } = useAuthStore.getState();
    expect(isAuthenticatedOnline(session_status)).toBe(false);
    expect(user).toBeNull();
    expect(error).toBe("Invalid login credentials");
    expect(loading).toBe(false);
  });

  it("prevents overlapping sign-in operations", async () => {
    let resolveSignIn: (val: SupabaseAuthResult) => void = () => {};
    const signInPromise = new Promise<SupabaseAuthResult>((resolve) => {
      resolveSignIn = resolve;
    });
    mockedSupabaseApi.signIn.mockReturnValue(signInPromise);

    const p1 = useAuthStore.getState().signIn("a@b.com", "pw");
    const p2 = useAuthStore.getState().signIn("c@d.com", "pw");

    resolveSignIn({
      connected: true,
      user_id: "user-1",
      email: "a@b.com",
      name: null,
    });

    await p1;
    await p2;

    expect(mockedSupabaseApi.signIn).toHaveBeenCalledTimes(1);
  });
});

describe("authStore sign-up", () => {
  it("signs up successfully with active session", async () => {
    const result: SupabaseAuthResult = {
      connected: true,
      user_id: "user-456",
      email: "newuser@example.com",
      name: "New User",
    };
    mockedSupabaseApi.signUp.mockResolvedValue(result);

    await useAuthStore.getState().signUp("newuser@example.com", "password123", "New User");

    expect(mockedSupabaseApi.signUp).toHaveBeenCalledWith("newuser@example.com", "password123", "New User");
    const { session_status, user } = useAuthStore.getState();
    expect(isAuthenticatedOnline(session_status)).toBe(true);
    expect(user).toEqual({ userId: "user-456", email: "newuser@example.com", name: "New User" });
  });

  it("sign-up requiring email confirmation shows unauthenticated", async () => {
    const result: SupabaseAuthResult = {
      connected: false,
      user_id: "",
      email: "",
      name: null,
    };
    mockedSupabaseApi.signUp.mockResolvedValue(result);

    await useAuthStore.getState().signUp("newuser@example.com", "password123");

    const { session_status, user } = useAuthStore.getState();
    expect(isAuthenticatedOnline(session_status)).toBe(false);
    expect(user).toBeNull();
  });

  it("sign-up failure sets error", async () => {
    mockedSupabaseApi.signUp.mockRejectedValue(new Error("Email already registered"));

    await useAuthStore.getState().signUp("user@example.com", "password123");

    const { session_status, user, error } = useAuthStore.getState();
    expect(isAuthenticatedOnline(session_status)).toBe(false);
    expect(user).toBeNull();
    expect(error).toBe("Email already registered");
  });
});

describe("authStore sign-out", () => {
  it("signs out successfully and clears user state", async () => {
    // First sign in
    mockedSupabaseApi.signIn.mockResolvedValue({
      connected: true,
      user_id: "user-123",
      email: "user@example.com",
      name: null,
    });
    await useAuthStore.getState().signIn("user@example.com", "password123");
    expect(isAuthenticatedOnline(useAuthStore.getState().session_status)).toBe(true);

    mockedSupabaseApi.signOut.mockResolvedValue(undefined);
    await useAuthStore.getState().signOut();

    expect(mockedSupabaseApi.signOut).toHaveBeenCalledTimes(1);
    const { session_status, user, error } = useAuthStore.getState();
    expect(isAuthenticatedOnline(session_status)).toBe(false);
    expect(user).toBeNull();
    expect(error).toBeNull();
  });

  it("sign-out failure sets error", async () => {
    mockedSupabaseApi.signOut.mockRejectedValue(new Error("Network error"));
    mockedSupabaseApi.status.mockResolvedValue({ session_status: "no_session", user_id: null, email: null, name: null, expires_at: null });

    await useAuthStore.getState().signOut();

    const { session_status, user, error, loading } = useAuthStore.getState();
    expect(isAuthenticatedOnline(session_status)).toBe(false);
    expect(user).toBeNull();
    expect(error).toBe("Network error");
    expect(loading).toBe(false);
  });

  it("prevents overlapping sign-out operations", async () => {
    let resolveSignOut: (val: void) => void = () => {};
    const signOutPromise = new Promise<void>((resolve) => {
      resolveSignOut = resolve;
    });
    mockedSupabaseApi.signOut.mockReturnValue(signOutPromise);

    const p1 = useAuthStore.getState().signOut();
    const p2 = useAuthStore.getState().signOut();

    resolveSignOut();

    await p1;
    await p2;

    expect(mockedSupabaseApi.signOut).toHaveBeenCalledTimes(1);
  });
});

describe("Discord sign-in", () => {
  it("waits for the backend session and ignores another sign-in click while pending", async () => {
    const pending = { pending_until: 1_900_000_000, error: null, session: null };
    mockedSupabaseApi.authProgress.mockResolvedValueOnce(pending);
    await useAuthStore.getState().signInWithDiscord();
    expect(useAuthStore.getState().discordPendingUntil).toBe(pending.pending_until);
    expect(useAuthStore.getState().user).toBeNull();
    await useAuthStore.getState().signInWithDiscord();
    expect(mockedSupabaseApi.signInWithDiscord).toHaveBeenCalledTimes(1);

    mockedSupabaseApi.authProgress.mockResolvedValueOnce({
      pending_until: null,
      error: null,
      session: {
        session_status: "authenticated_online",
        user_id: "discord-user",
        email: "listener@example.test",
        name: "Listener",
        avatar_url: "https://cdn.discordapp.com/avatar.png",
        expires_at: 1_900_003_600,
      },
    });
    await useAuthStore.getState().syncAuthCallbacks();
    expect(useAuthStore.getState().discordPendingUntil).toBeNull();
    expect(useAuthStore.getState().user).toMatchObject({
      userId: "discord-user", name: "Listener", avatarUrl: "https://cdn.discordapp.com/avatar.png",
    });
  });

  it("keeps a denied callback unauthenticated and supports cancelling the pending attempt", async () => {
    mockedSupabaseApi.authProgress.mockResolvedValueOnce({
      pending_until: 1_900_000_000, error: "Discord sign-in was denied or cancelled.", session: null,
    }).mockResolvedValueOnce({ pending_until: null, error: null, session: null });
    await useAuthStore.getState().syncAuthCallbacks();
    expect(useAuthStore.getState().discordError).toContain("denied");
    expect(useAuthStore.getState().user).toBeNull();

    await useAuthStore.getState().cancelDiscord();
    expect(mockedSupabaseApi.cancelDiscord).toHaveBeenCalledTimes(1);
    expect(useAuthStore.getState().discordPendingUntil).toBeNull();
    expect(useAuthStore.getState().discordError).toBeNull();
  });
});

describe("email confirmation", () => {
  it("keeps the confirmed session when the original signup response arrives later", async () => {
    let finish!: (result: SupabaseAuthResult) => void;
    mockedSupabaseApi.signUp.mockReturnValue(new Promise((resolve) => { finish = resolve; }));
    const signup = useAuthStore.getState().signUp("listener@example.test", "FixturePass!");
    mockedSupabaseApi.authProgress.mockResolvedValue({
      pending_until: null, error: null, session: null,
      email_confirmation: { error: null, session: {
        session_status: "authenticated_online", user_id: "email-user", email: "listener@example.test",
        name: "Listener", expires_at: 1700000000,
      } },
    });
    await useAuthStore.getState().syncAuthCallbacks();
    finish({ connected: false, user_id: "email-user", email: "listener@example.test", name: null });
    await signup;
    expect(useAuthStore.getState().user?.userId).toBe("email-user");
    expect(useAuthStore.getState().loading).toBe(false);
  });

  it("keeps expired email links separate from a pending Discord sign-in", async () => {
    mockedSupabaseApi.authProgress.mockResolvedValue({
      pending_until: 1_900_000_000, error: null, session: null,
      email_confirmation: { error: "The link expired.", session: null },
    });
    await useAuthStore.getState().syncAuthCallbacks();
    expect(useAuthStore.getState().discordPendingUntil).toBe(1_900_000_000);
    expect(useAuthStore.getState().discordError).toBeNull();
    expect(useAuthStore.getState().user).toBeNull();
  });
});
