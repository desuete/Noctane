import { NoctaneMark } from "@/components/ui/NoctaneMark";
import { useEffect, useId, useRef, useState, type ComponentPropsWithoutRef, type ReactNode } from "react";
import { ChevronDown, FolderPlus, Heart, Home, Inbox, LibraryBig, ListMusic, Loader2, PanelLeftClose, Search, Settings, UserRound } from "lucide-react";
import type { LucideIcon } from "lucide-react";
import { Artwork } from "@/components/ui/Artwork";
import { useImportStore } from "@/store/importStore";
import { useLibraryStore } from "@/store/libraryStore";
import { useAuthStore } from "@/store/authStore";
import { navigate, sectionOf, useRoute, type Route, type SectionId } from "@/store/navigationStore";

const NAV_ITEMS = [
  { id: "home", label: "Home", icon: Home, route: { page: "home" } },
  { id: "search", label: "Search", icon: Search, route: { page: "search" } },
  { id: "library", label: "Your Library", icon: LibraryBig, route: { page: "library" } },
  { id: "liked", label: "Liked Songs", icon: Heart, route: { page: "liked" } },
  { id: "playlists", label: "Playlists", icon: ListMusic, route: { page: "playlists" } },
] satisfies { id: SectionId; label: string; icon: LucideIcon; route: Route }[];

type RailButtonProps = Omit<ComponentPropsWithoutRef<"button">, "type" | "className"> & { label: string };

function RailButton({ label, children, ...props }: RailButtonProps) {
  return (
    <button type="button" className="sidebar-button" title={label} aria-label={label} {...props}>
      {children}
      <span className="sidebar-visible-name" aria-hidden="true">{label}</span>
    </button>
  );
}

function ImportButton() {
  const running = useImportStore((s) => s.status === "running");
  const progress = useImportStore((s) => s.progress);
  const openDialog = useImportStore((s) => s.openDialog);
  const label = running
    ? progress ? `Importing ${progress.processed}/${progress.total}` : "Importing…"
    : "Import Music";

  return (
    <RailButton label={label} onClick={openDialog}>
      {running ? <Loader2 size={20} className="animate-spin" aria-hidden="true" /> : <FolderPlus size={20} aria-hidden="true" />}
    </RailButton>
  );
}

function RailPopover({ label, icon, active, onNavigate, children }: {
  label: string;
  icon: ReactNode;
  active?: boolean;
  onNavigate?: () => void;
  children: (select: (route: Route) => void) => ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const container = useRef<HTMLDivElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const id = useId();

  useEffect(() => {
    if (!open) return;
    function dismissOutside(event: PointerEvent) {
      if (!container.current?.contains(event.target as Node)) setOpen(false);
    }
    window.addEventListener("pointerdown", dismissOutside);
    panel.current?.querySelector("button")?.focus();
    return () => window.removeEventListener("pointerdown", dismissOutside);
  }, [open]);

  function close() {
    container.current?.querySelector("button")?.focus();
    setOpen(false);
  }

  return (
    <div
      className="sidebar-popover-anchor"
      ref={container}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget)) setOpen(false);
      }}
      onKeyDown={(event) => {
        if (open && event.key === "Escape") {
          event.stopPropagation();
          close();
        }
      }}
    >
      <RailButton label={label} aria-expanded={open} aria-controls={id} data-current={active || undefined} onClick={() => setOpen(!open)}>
        {icon}
      </RailButton>
      <div id={id} ref={panel} className="sidebar-popover" role="group" aria-label={label} hidden={!open}>
        {open && children((route) => {
          navigate(route);
          onNavigate?.();
          close();
        })}
      </div>
    </div>
  );
}

function PlaylistShortcuts({ currentId, onNavigate }: { currentId?: number; onNavigate?: () => void }) {
  const playlists = useLibraryStore((s) => s.playlists);
  if (!playlists.length) return null;

  return (
    <ul className="sidebar-playlists" aria-label="Playlist shortcuts">
      {playlists.map(({ id, name, artworkPath }) => (
        <li key={id}>
          <RailButton label={name} data-current={currentId === id || undefined} onClick={() => {
            navigate({ page: "playlist", id });
            onNavigate?.();
          }}>
            <Artwork path={artworkPath} kind="playlist" className="sidebar-playlist-cover" />
          </RailButton>
        </li>
      ))}
    </ul>
  );
}

function ProfileButton({ active, onNavigate }: { active: SectionId; onNavigate?: () => void }) {
  const displayName = useAuthStore((s) => s.user && (s.user.name?.trim() || s.user.username || "Noctane profile"));
  const avatar = useAuthStore((s) => s.user?.avatarUrl);
  const [failedAvatar, setFailedAvatar] = useState<string>();
  const initials = displayName?.split(/\s+/).slice(0, 2).map((part) => Array.from(part)[0]).join("").toUpperCase();

  return (
    <RailPopover
      label="Profile menu"
      onNavigate={onNavigate}
      active={active === "profile" || active === "settings"}
      icon={(
        <span className="sidebar-profile" aria-hidden="true">
          <span className="sidebar-avatar">
            {avatar && avatar !== failedAvatar
              ? <img src={avatar} alt="" width={46} height={46} referrerPolicy="no-referrer" onError={() => setFailedAvatar(avatar)} />
              : initials || <UserRound size={15} />}
          </span>
          <ChevronDown className="sidebar-profile-chevron" size={14} />
          <span className="sidebar-account-name">{displayName || "Local profile"}</span>
        </span>
      )}
    >
      {(select) => (
        <>
          {displayName && <p className="sidebar-profile-name">{displayName}</p>}
          <button type="button" className="sidebar-popover-item" aria-current={active === "profile" ? "page" : undefined} onClick={() => select({ page: "profile", id: "me" })}>
            <UserRound size={16} aria-hidden="true" /> Profile
          </button>
          <button type="button" className="sidebar-popover-item" aria-current={active === "settings" ? "page" : undefined} onClick={() => select({ page: "settings" })}>
            <Settings size={16} aria-hidden="true" /> Settings
          </button>
        </>
      )}
    </RailPopover>
  );
}

export function Sidebar({ onNavigate }: { onNavigate?: () => void }) {
  const route = useRoute();
  const [collapsed, setCollapsed] = useState(true);
  const toggleLabel = collapsed ? "Expand sidebar" : "Collapse sidebar";
  const section = sectionOf(route);
  const active = section === "songs" || section === "artists" || section === "albums" ? "library" : section;

  return (
    <aside className="app-sidebar" data-collapsed={collapsed || undefined}>
      <div className="sidebar-identity" data-tauri-drag-region>
        {!collapsed && <NoctaneMark className="sidebar-brand" />}
        <span className="sidebar-wordmark" translate="no">Noctane</span>
        <button type="button" className="topbar-arrow sidebar-toggle" title={toggleLabel} aria-label={toggleLabel}
          aria-expanded={!collapsed} onClick={() => setCollapsed(!collapsed)}>
          {collapsed ? <NoctaneMark className="sidebar-brand" /> : <PanelLeftClose size={17} aria-hidden="true" />}
        </button>
      </div>

      <nav className="sidebar-nav" aria-label="Main navigation">
        {NAV_ITEMS.map(({ id, label, icon: Icon, route: destination }) => (
          <div className="sidebar-nav-entry" key={id} data-section={id}>
            <RailButton label={label} aria-current={active === id ? "page" : undefined} onClick={() => {
              navigate(destination);
              onNavigate?.();
            }}>
              <Icon size={21} aria-hidden="true" />
            </RailButton>
            {id === "playlists" && <PlaylistShortcuts currentId={route.page === "playlist" ? route.id : undefined} onNavigate={onNavigate} />}
          </div>
        ))}
      </nav>

      <div className="sidebar-footer">
        <div className="sidebar-footer-actions">
          <RailButton label="Inbox" aria-current={active === "inbox" ? "page" : undefined} onClick={() => {
            navigate({ page: "inbox" });
            onNavigate?.();
          }}>
            <Inbox size={19} aria-hidden="true" />
          </RailButton>
          <ImportButton />
        </div>
        <div className="sidebar-profile-row">
          <ProfileButton active={active} onNavigate={onNavigate} />
        </div>
      </div>
    </aside>
  );
}
