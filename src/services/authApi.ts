import { invoke } from "@tauri-apps/api/core";
import type { GoogleAuthConnectResponse, GoogleAuthStatus } from "@/types/auth";

/** Google OAuth with a backend-owned loopback listener and PKCE session. */
export const authApi = {
  connect: (clientId?: string, clientSecret?: string) =>
    invoke<GoogleAuthConnectResponse>("auth_google_connect", { req: { clientId, clientSecret } }),
  callback: (attemptId: string) => invoke<GoogleAuthStatus>("auth_google_callback", { attemptId }),
  status: () => invoke<GoogleAuthStatus>("auth_google_status"),
  disconnect: () => invoke<void>("auth_google_disconnect"),
};
