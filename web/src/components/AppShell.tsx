import { Link, NavLink, Outlet, useLocation, useNavigate } from "react-router-dom";
import { LayoutDashboard, LogOut, Plus, UserPlus } from "lucide-react";
import { logout } from "../api/auth";
import { useAction } from "../lib/useAction";
import { useMe } from "../lib/useMe";
import { ErrorAlert } from "./ErrorAlert";
import { errorAlertProps } from "./states/fromApiError";
import { buttonVariants } from "./ui/button";
import { ThemeToggle } from "./ThemeToggle";

const navClass = ({ isActive }: { isActive: boolean }) =>
  `flex items-center gap-2 rounded-[var(--radius)] px-3 py-2 text-sm transition-colors ${
    isActive ? "bg-accent-subtle font-medium text-accent-hover" : "text-fg-muted hover:bg-surface-2 hover:text-fg"
  }`;

export function AppShell() {
  const { pathname } = useLocation();
  const navigate = useNavigate();
  const { me, error } = useMe();
  const signOut = useAction();

  return (
    <div className="flex min-h-screen flex-col bg-bg text-fg md:flex-row">
      <aside
        className="flex shrink-0 flex-wrap items-center gap-x-2 border-b border-border bg-surface p-3 md:w-[230px] md:flex-col md:flex-nowrap md:items-stretch md:border-r md:border-b-0 md:p-4"
        aria-label="Primary"
      >
        <div className="flex items-center gap-2 px-1 font-semibold tracking-tight md:mb-6">
          <img src="/logo-tile.svg" alt="" width={28} height={28} className="h-7 w-7" />
          EMaigrator
        </div>
        <nav className="flex flex-wrap gap-1 md:flex-col">
          <NavLink to="/" className={navClass}><LayoutDashboard size={16} aria-hidden /> Dashboard</NavLink>
          {me?.isAdmin ? <NavLink to="/invite" className={navClass}><UserPlus size={16} aria-hidden /> Invite</NavLink> : null}
        </nav>
        <div className="ml-auto flex min-w-0 flex-wrap items-center md:mt-auto md:ml-0 md:flex-col md:items-stretch">
          {me ? <p className="px-3 text-sm break-all">{me.email}</p> : null}
          <button
            type="button"
            aria-disabled={signOut.busy}
            onClick={() => void signOut.run(logout, () => navigate("/login"))}
            className="flex items-center gap-2 rounded-[var(--radius)] px-3 py-2 text-left text-sm text-fg-muted transition-colors hover:bg-surface-2 hover:text-fg"
          >
            <LogOut size={16} aria-hidden /> Sign out
          </button>
        </div>
      </aside>
      <div className="flex min-w-0 flex-1 flex-col">
        <header className="z-10 flex min-h-[58px] flex-wrap items-center justify-between gap-x-3 gap-y-2 border-b border-border bg-bg/80 px-4 py-2 backdrop-blur md:sticky md:top-0 md:px-6">
          <h1 className="text-[length:var(--fs-h2)] font-semibold">{pathname === "/invite" ? "Invite a colleague" : "Migrations"}</h1>
          <div className="flex flex-wrap items-center gap-3">
            <Link to="/migrations/new" className={buttonVariants({ size: "sm" })}>
              <Plus size={16} aria-hidden /> New Migration
            </Link>
            <ThemeToggle />
          </div>
        </header>
        <main className="flex-1 overflow-auto p-4 md:p-6">
          {signOut.error ? (
            <div className="mb-6">
              <ErrorAlert {...errorAlertProps(signOut.error)} message={`You are still signed in. ${signOut.error.message}`} />
            </div>
          ) : null}
          {error ? (
            <div className="mb-6">
              <ErrorAlert
                {...errorAlertProps(error)}
                message={`Your account could not be loaded. ${error.message} Reload this page to try again.`}
              />
            </div>
          ) : null}
          <Outlet context={me} />
        </main>
      </div>
    </div>
  );
}
