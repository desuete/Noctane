import { useState } from "react";
import { Mail, UserRound } from "lucide-react";
import { useAuthStore } from "@/store/authStore";

export function AccountIdentity({ profile = false }: { profile?: boolean }) {
  const user = useAuthStore((state) => state.user);
  const status = useAuthStore((state) => state.session_status);
  const initialized = useAuthStore((state) => state.initialized);
  const [failedAvatar, setFailedAvatar] = useState<string>();
  const Heading = profile ? "h1" : "h3";
  const name = user?.name?.trim();
  const username = user?.username?.trim().replace(/^@+/, "");
  const email = user?.email?.trim();
  const title = name || (username ? `@${username}` : email)
    || (user || status === "stored_session_offline" || status === "refresh_required" ? "Noctane account" : "Local listener");
  const handle = username && name && username.toLowerCase() !== name.replace(/^@+/, "").toLowerCase()
    ? `@${username}` : null;
  const avatar = user?.avatarUrl;
  const joined = user?.createdAt && new Date(user.createdAt);
  const joinedLabel = joined && !Number.isNaN(joined.getTime())
    ? new Intl.DateTimeFormat(undefined, { dateStyle: "long", timeZone: "UTC" }).format(joined) : null;
  const accountStatus = !initialized ? "Checking session…"
    : user ? "Signed in"
      : status === "stored_session_offline" ? "Session saved · Offline"
        : status === "refresh_required" || status === "session_invalid" ? "Sign-in required"
          : status === "restore_failed" ? "Session check failed"
            : status === "not_configured" ? "Sign-in unavailable" : "On this device";

  return (
    <div className="account-identity">
      <span className="account-avatar" aria-hidden="true">
        <UserRound />
        {avatar && avatar !== failedAvatar && (
          <img src={avatar} alt="" referrerPolicy="no-referrer" onError={() => setFailedAvatar(avatar)} />
        )}
      </span>
      <div className="min-w-0">
        <Heading className="account-identity-name">{title}</Heading>
        {(handle || (email && email.toLowerCase() !== title.toLowerCase())) && (
          <div className="account-identity-details">
            {handle && <span>{handle}</span>}
            {email && email.toLowerCase() !== title.toLowerCase() && <span>{email}</span>}
          </div>
        )}
        <div className="account-identity-meta">
          {user?.provider && (
            <span className="account-provider">
              {user.provider === "email" && <Mail size={13} aria-hidden="true" />}
              {user.provider === "discord" ? "Discord" : "Email"}
            </span>
          )}
          <span className="account-status" data-connected={!!user}>{accountStatus}</span>
          {profile && joinedLabel && <span>Joined <time dateTime={user?.createdAt ?? undefined}>{joinedLabel}</time></span>}
        </div>
      </div>
    </div>
  );
}
