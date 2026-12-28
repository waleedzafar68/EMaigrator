import { Fragment, useEffect, useRef, useState } from "react";
import { Link, NavLink, Outlet, useMatch, useNavigate, useNavigationType } from "react-router-dom";
import { LayoutDashboard, LogOut, Plus, UserPlus } from "lucide-react";
import { logout } from "../api/auth";
import { useAction } from "../lib/useAction";
import { useMe } from "../lib/useMe";
import { useTitle } from "../lib/useTitle";
import { ErrorAlert } from "./ErrorAlert";
import { errorAlertProps } from "./states/fromApiError";
import { buttonVariants } from "./ui/button";
import { ThemeToggle } from "./ThemeToggle";

const navClass = ({ isActive }: { isActive: boolean }) =>
  `flex items-center gap-2 rounded-[var(--radius)] px-3 py-2 text-sm transition-colors ${
    isActive ? "bg-accent-subtle font-medium text-accent-hover" : "text-fg-muted hover:bg-surface-2 hover:text-fg"
  }`;

export function AppShell() {
  const isInvite = useMatch("/invite") !== null;
  // That page has its own next step, and only one button may be filled.
  const isResults = useMatch("/migrations/:id/results") !== null;
  const title = isInvite ? "Invite a colleague" : "Migrations";
  const navigate = useNavigate();
  const account = useMe();
  const { me, error } = account;
  const signOut = useAction();
  useTitle(title);
  const heading = useRef<HTMLHeadingElement>(null);
  const [isOpened] = useState(useNavigationType() === "POP");
  // After a sign-in, whose button is gone. An address that is opened starts at its top, as everywhere.
  useEffect(() => { if (!isOpened) heading.current?.focus(); }, [isOpened]);
  const [person, setPerson] = useState({ id: me?.id, changes: 0 });
  if (me && me.id !== person.id) setPerson({ id: me.id, changes: person.changes + (person.id ? 1 : 0) });

  return (
    <div className="flex min-h-screen flex-col bg-bg text-fg md:flex-row">
      <aside
        className="flex shrink-0 flex-wrap items-center gap-x-2 print:hidden border-b border-border bg-surface p-3 md:w-[230px] md:flex-col md:flex-nowrap md:items-stretch md:border-r md:border-b-0 md:p-4"
        aria-label="Primary"
      >
        <div className="flex items-center gap-2 px-1 font-semibold tracking-tight md:mb-6">
          <img src="/logo-tile.svg" alt="" width={28} height={28} className="h-7 w-7" />
          EMaigrator
        </div>
        <nav className="flex flex-wrap gap-1 md:flex-col">
          {/* Every page but that one is about migrations. */}
          <Link to="/" aria-current={isInvite ? undefined : "page"} className={navClass({ isActive: !isInvite })}>
            <LayoutDashboard size={16} aria-hidden /> Migrations
          </Link>
          {me?.isAdmin ? <NavLink to="/invite" className={navClass}><UserPlus size={16} aria-hidden /> Invite</NavLink> : null}
        </nav>
        <div className="ml-auto flex min-w-0 flex-wrap items-center md:mt-auto md:ml-0 md:flex-col md:items-stretch">
          {me ? <p className="hidden px-3 text-sm break-all md:block">{me.email}</p> : null}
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
        <header className="z-10 print:hidden flex min-h-[58px] flex-wrap items-center justify-between gap-x-3 gap-y-2 border-b border-border bg-bg/80 px-4 py-2 backdrop-blur md:sticky md:top-0 md:px-6">
          <h1 ref={heading} tabIndex={-1} className="text-[length:var(--fs-h2)] font-semibold outline-none!">{title}</h1>
          <div className="flex flex-wrap items-center gap-3">
            <Link to="/migrations/new" className={buttonVariants({ size: "sm", variant: isResults ? "outline" : "default" })}>
              <Plus size={16} aria-hidden /> New migration
            </Link>
            <ThemeToggle />
          </div>
        </header>
        {/* On paper a box that scrolls can lose its end, such as the last rows of a long log. */}
        <main className="flex-1 overflow-auto p-4 md:p-6 print:overflow-visible">
          {signOut.error ? (
            <div className="mb-6">
              <ErrorAlert
                {...errorAlertProps(signOut.error)}
                message={`You are still signed in. ${
                  signOut.error.traceId
                    ? "Try to sign out again. If it happens again, report the trace id under Technical details."
                    : `${signOut.error.message} Try to sign out again.`
                }`}
              />
            </div>
          ) : null}
          {error ? (
            <div className="mb-6">
              <ErrorAlert
                {...errorAlertProps(error)}
                message={`Your account could not be loaded. ${
                  error.traceId
                    ? "Reload this page. If it happens again, report the trace id under Technical details."
                    : `${error.message} Reload this page to try again.`
                }`}
              />
            </div>
          ) : null}
          {/* Nothing of the person before stays on the page. */}
          <Fragment key={person.changes}><Outlet context={account} /></Fragment>
        </main>
      </div>
    </div>
  );
}
