import clsx from "clsx";
import { Boxes, ExternalLink, Layers, LayoutDashboard, LogOut, Menu, Settings, Shield, Users, X } from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ComponentType, type ReactNode } from "react";
import { NavLink, Outlet, useLocation, useOutletContext } from "react-router-dom";
import { api, can, type Me } from "../lib/api";
import { SETTINGS_TABS } from "../lib/settingsTabs";
import { BrandingFooter, BrandMark } from "./Branding";
import { backdropClass, IconButton, SectionLabel, useModalFocus } from "./ui";

type NavItem = {
  to: string;
  label: string;
  icon: ComponentType<{ size?: number }>;
  /** Right-aligned count, shown once the sidebar knows it. */
  badge?: number;
  /** Sub-nav rendered while this item is the active one. */
  children?: { to: string; label: string }[];
};

type NavGroup = { label?: string; items: NavItem[] };

type NavCounts = { users?: number; roles?: number };
type ReportCounts = (counts: NavCounts) => void;

/** For a page that lists what the menu counts: hands it the number it just
 *  loaded, so the two agree after an addition or a deletion. */
export function useReportCounts(): ReportCounts {
  return useOutletContext<ReportCounts>();
}

function useNavGroups(me: Me): { groups: NavGroup[]; reportCounts: ReportCounts } {
  const [counts, setCounts] = useState<NavCounts>({});
  const reportCounts = useCallback<ReportCounts>((next) => setCounts((c) => ({ ...c, ...next })), []);

  // Counts are decoration, so a failed fetch just leaves the badge off.
  useEffect(() => {
    if (can(me, "users.read")) {
      api
        .listUsers()
        .then((users) => reportCounts({ users: users.length }))
        .catch(() => {});
    }
    if (can(me, "roles.read")) {
      api
        .listRoles()
        .then((roles) => reportCounts({ roles: roles.length }))
        .catch(() => {});
    }
  }, [me, reportCounts]);

  const groups: NavGroup[] = [];

  if (can(me, "dashboard.read")) {
    groups.push({ label: "Overview", items: [{ to: "/dashboard", label: "Dashboard", icon: LayoutDashboard }] });
  }

  const people: NavItem[] = [];
  if (can(me, "users.read")) {
    people.push({ to: "/users", label: "Users", icon: Users, badge: counts.users });
  }
  if (can(me, "roles.read")) {
    people.push({ to: "/roles", label: "Roles", icon: Shield, badge: counts.roles });
  }
  if (people.length) groups.push({ label: "People", items: people });

  if (can(me, "workspaces.read")) {
    groups.push({ label: "Compute", items: [{ to: "/workspaces", label: "Workspaces", icon: Boxes }] });
  } else if (can(me, "workspaces.use")) {
    // A member has one workspace, so the nav names it rather than the fleet.
    groups.push({ items: [{ to: "/workspaces", label: "My workspace", icon: Boxes }] });
  }

  if (can(me, "settings.read")) {
    groups.push({
      label: "Configure",
      items: [
        { to: "/environments", label: "Environments", icon: Layers },
        {
          to: "/settings",
          label: "Settings",
          icon: Settings,
          children: SETTINGS_TABS.map((tab) => ({ to: `/settings/${tab.slug}`, label: tab.label })),
        },
      ],
    });
  }

  return { groups, reportCounts };
}

/** One row of the menu; a tap target on a phone. */
function rowClass(active: boolean) {
  return clsx(
    "flex items-center gap-2.5 rounded-md px-3 py-1.5 text-sm transition-colors max-md:min-h-11 max-md:text-[15px]",
    "focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none",
    active ? "bg-surface-active text-text-bright" : "text-text-dim hover:bg-surface-hover hover:text-text",
  );
}

function NavRow({ item, active }: { item: NavItem; active: boolean }) {
  const Icon = item.icon;
  return (
    <NavLink to={item.to} className={rowClass(active)}>
      <Icon size={15} />
      <span className="flex-1">{item.label}</span>
      {item.badge !== undefined && <span className="text-[13px] text-text-hint">{item.badge}</span>}
    </NavLink>
  );
}

/** The menu on a phone: the sidebar, over the page. Mounted only while open. */
function PhoneMenu({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  const panel = useRef<HTMLDivElement>(null);
  useModalFocus(panel, onClose);

  // Turning a tablet can reach the width where the sidebar is always there.
  useEffect(() => {
    const wide = window.matchMedia("(width >= 48rem)");
    wide.addEventListener("change", onClose);
    return () => wide.removeEventListener("change", onClose);
  }, [onClose]);

  return (
    <div className={clsx(backdropClass, "md:hidden")} onClick={(e) => e.target === e.currentTarget && onClose()}>
      <div
        ref={panel}
        id="phone-menu"
        role="dialog"
        aria-modal="true"
        aria-label="Menu"
        tabIndex={-1}
        className="relative flex h-full w-[min(85vw,400px)] flex-col bg-canvas shadow-2xl focus:outline-none"
      >
        {children}
        <IconButton onClick={onClose} aria-label="Close menu" className="absolute top-2.5 right-2">
          <X size={18} />
        </IconButton>
      </div>
    </div>
  );
}

export function AppShell({ me, onLogout }: { me: Me; onLogout: () => Promise<void> }) {
  const { groups, reportCounts } = useNavGroups(me);
  const { pathname, key } = useLocation();
  // Open for the page it was opened on, so going anywhere closes it.
  const [menuOpenAt, setMenuOpenAt] = useState<string | null>(null);
  const menuOpen = menuOpenAt === key;
  // Forgotten on the way, or Back to that page would open it again.
  if (menuOpenAt !== null && !menuOpen) setMenuOpenAt(null);
  const closeMenu = useCallback(() => setMenuOpenAt(null), []);
  const [workspaceOrigin, setWorkspaceOrigin] = useState<string | null>(null);

  useEffect(() => {
    if (!can(me, "workspaces.use")) return;
    api
      .myWorkspace()
      .then((w) => setWorkspaceOrigin(w.proxy_origin))
      .catch(() => {});
  }, [me]);

  async function logout() {
    await api.logout();
    await onLogout();
  }

  const menu = (
    <>
      <div className="flex h-14 shrink-0 items-center px-5 max-md:h-16">
        <BrandMark textClassName="text-sm font-semibold text-text-bright max-md:text-base" />
      </div>

      <nav aria-label="Main" className="min-h-0 flex-1 overflow-y-auto px-2 py-2">
        {groups.map((group, i) => (
          <div key={group.label ?? i} className="mb-4">
            {group.label && <SectionLabel className="mb-1.5 px-3">{group.label}</SectionLabel>}
            {group.items.map((item) => {
              const active = pathname === item.to || pathname.startsWith(`${item.to}/`);
              return (
                <div key={item.to}>
                  <NavRow item={item} active={active} />
                  {active &&
                    item.children?.map((child) => (
                      <NavLink
                        key={child.to}
                        to={child.to}
                        className={({ isActive }) =>
                          clsx(rowClass(false), "pl-[37px]", isActive && "text-text-bright!")
                        }
                      >
                        {child.label}
                      </NavLink>
                    ))}
                </div>
              );
            })}
          </div>
        ))}
      </nav>

      <div className="shrink-0 px-2 py-2.5 max-md:pb-[max(10px,env(safe-area-inset-bottom))]">
        {workspaceOrigin && (
          <a
            // The exit param ends any admin access to another user's
            // workspace first, so this link always opens YOUR workspace.
            href={`${workspaceOrigin}/?cityhall_ws_exit=1`}
            target="_blank"
            rel="noreferrer"
            className={rowClass(false)}
          >
            <ExternalLink size={15} />
            Open workspace
          </a>
        )}
        <div className="flex items-center gap-1">
          <NavLink to="/account" className={({ isActive }) => clsx(rowClass(isActive), "min-w-0 flex-1")}>
            <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-accent-soft text-[11px] font-medium text-accent-bright uppercase">
              {me.username.slice(0, 1)}
            </span>
            <span className="truncate">{me.username}</span>
          </NavLink>
          <IconButton onClick={logout} aria-label="Log out" title="Log out">
            <LogOut size={15} />
          </IconButton>
        </div>
        <BrandingFooter className="mt-2 px-3" />
      </div>
    </>
  );

  return (
    <div className="relative flex h-full min-h-0">
      <aside className="flex w-[220px] shrink-0 flex-col max-md:hidden">{menu}</aside>
      {/* Sits in the space PageHeader leaves for it, and stays put across pages
          so focus has somewhere to return to. */}
      <button
        type="button"
        aria-label="Open menu"
        aria-haspopup="dialog"
        aria-expanded={menuOpen}
        onClick={() => setMenuOpenAt(key)}
        className="absolute top-2.5 left-3 flex size-11 items-center justify-center rounded-full border border-border/60 bg-surface-raised text-text shadow-md focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none md:hidden"
      >
        <Menu size={18} />
      </button>
      {menuOpen && <PhoneMenu onClose={closeMenu}>{menu}</PhoneMenu>}

      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <Outlet context={reportCounts} />
      </div>
    </div>
  );
}

/** The header inside the content column: page title, meta, page actions. On a
    phone it leaves room on the left for the menu button. */
export function PageHeader({ title, meta, actions }: { title: ReactNode; meta?: ReactNode; actions?: ReactNode }) {
  return (
    <header className="flex h-14 shrink-0 items-center justify-between gap-4 px-[26px] max-md:h-16 max-md:gap-2 max-md:pr-3 max-md:pl-[68px]">
      <div className="flex min-w-0 items-baseline gap-2.5 max-md:flex-col max-md:gap-0">
        <h1 className="max-w-full truncate text-lg font-semibold text-text-bright max-md:leading-tight">{title}</h1>
        {meta && <span className="max-w-full truncate text-[13px] text-text-hint max-md:leading-tight">{meta}</span>}
      </div>
      {actions && <div className="flex shrink-0 items-center gap-2">{actions}</div>}
    </header>
  );
}

/** Scrolling content area under the page header. `relative` keeps visually
    hidden inputs inside it, where they cannot lengthen the document. */
export function PageBody({ className, children }: { className?: string; children: ReactNode }) {
  return (
    <div className={clsx("relative flex-1 overflow-y-auto px-4 pt-2 pb-12 md:px-[26px]", className)}>{children}</div>
  );
}
