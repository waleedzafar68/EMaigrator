import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { Link } from "react-router-dom";
import { ArrowRight, LayoutGrid, List } from "lucide-react";
import { type Link as StreamLink, openEvents } from "../api/events";
import { listMigrations } from "../api/migrations";
import type { JobStatus, Migration } from "../api/types";
import { Announcer } from "../components/Announcer";
import { ErrorAlert } from "../components/ErrorAlert";
import { ProgressBar } from "../components/ProgressBar";
import { providerName } from "../components/ProviderRoute";
import { errorAlertProps } from "../components/states/fromApiError";
import { ReconnectingIndicator } from "../components/states/ReconnectingIndicator";
import { Skeleton } from "../components/states/Skeleton";
import { statusBar, StatusChip, statusText } from "../components/StatusChip";
import { Button, buttonVariants } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { useKeepFocus } from "../lib/useKeepFocus";
import { useReturn } from "../lib/useReturn";
import { useRows } from "../lib/useRows";
import { count, howFar, nameOf, timeOf } from "../wizard/format";
import { isLive, stepFor } from "../wizard/ResumeStep";
import { byProgress, byStatus } from "../wizard/useRun";

type Layout = "cards" | "list";

const GROUPS: [name: string, JobStatus[]][] = [
  ["Needs you", ["AwaitingApproval", "Partial", "Failed"]],
  ["In progress", ["PreFlight", "Running", "Paused"]],
  ["Drafts", ["Draft"]],
  ["Ended", ["Completed", "Cancelled"]],
];

function actionFor(m: Migration): { to: string; label: string; variant: "default" | "outline" } {
  const step = stepFor(m);
  const to = `/migrations/${m.id}/${step}`;
  switch (m.status) {
    case "AwaitingApproval": return { to, label: "Review and approve", variant: "default" };
    case "Partial":
    case "Failed": return { to, label: "See the results", variant: "default" };
    case "Completed":
    case "Cancelled": return { to, label: step === "results" ? "See the results" : "View", variant: "outline" };
    case "Draft": return { to: `/migrations/${m.id}`, label: "Continue setup", variant: "outline" };
    case "Running":
    case "Paused": return { to, label: "See how far it is", variant: "outline" };
    default: return { to, label: "View", variant: "outline" };
  }
}

/** "Copying: 2, Complete: 5." It changes with the status of a job, and with nothing else. */
function summary(items: Migration[]): string {
  const counts = new Map<string, number>();
  for (const m of items) counts.set(statusText(m), (counts.get(statusText(m)) ?? 0) + 1);
  return `${[...counts].map(([text, n]) => `${text}: ${n}`).join(", ")}.`;
}

function Welcome() {
  return (
    <div className="mx-auto max-w-[560px] py-24 text-center">
      <div className="mx-auto mb-6 flex h-14 w-14 items-center justify-center rounded-2xl bg-accent-subtle text-accent">
        <ArrowRight size={26} aria-hidden />
      </div>
      <h2 className="text-[length:var(--fs-display)] font-semibold tracking-tight">Copy your email, safely.</h2>
      <p className="mx-auto mt-3 max-w-[44ch] text-fg-muted">
        EMaigrator copies a mailbox from one provider to another. Your old mailbox is never changed.
      </p>
      <Link to="/migrations/new" className={`mt-8 ${buttonVariants({ size: "lg" })}`}>Start your first migration</Link>
    </div>
  );
}

export function Dashboard() {
  const shown = useRef<{ items: Migration[]; nextAfter: string | null } | null>(null);
  // As many as are shown, so that a job that is gone leaves the list. The server gives 500 at most.
  const ask = useCallback(() => listMigrations({ limit: Math.min(500, Math.max(100, shown.current?.items.length ?? 0)) }), []);
  const { page, error, tell, watch, read, readSoon, append } = useRows<Migration>(ask);
  const [link, setLink] = useState<StreamLink>("connecting");
  const more = useAction();
  const [isAtTop, setIsAtTop] = useState(false); // the pressed one of the two buttons for more
  const again = useAction();
  const frame = useRef<HTMLDivElement>(null);
  const keepFocus = useKeepFocus(frame);
  const [layout, setLayout] = useState<Layout>(
    (localStorage.getItem("em-dash-layout") as Layout) ?? "cards",
  );

  useEffect(() => { shown.current = page; }, [page]);
  useEffect(() => { void read(); }, [read]);
  useReturn(readSoon);
  useEffect(() => { if (error && shown.current) readSoon(); }, [error, readSoon]);

  // Not before the list is there: the first snapshot would find no row.
  const hasRows = page !== null && page.items.length > 0;
  useEffect(() => {
    if (!hasRows) return;
    const change = (changes: [string, Partial<Migration>][]) => {
      tell(changes);
      const { items, nextAfter } = shown.current!;
      const known = new Map(items.map((m) => [m.id, m]));
      const last = nextAfter ? items.at(-1)!.id : ""; // an older one comes with "Show older migrations"
      const isNew = (id: string) => !known.has(id) && id > last;
      // The stream does not tell `startedAt`, and a cancelled job has results only with it.
      const hasStarted = (id: string, status?: JobStatus) => status && isLive({ status }) && known.get(id)?.startedAt === null;
      if (changes.some(([id, { status }]) => isNew(id) || hasStarted(id, status))) readSoon();
    };
    return openEvents(null, {
      link: setLink,
      poll: readSoon,
      snapshot: ({ migrations }) => change(migrations.map((job) => [job.id, job])),
      progress: (news) => change([[news.migrationId, byProgress(news)]]),
      status: ({ migrationId, status }) => change([[migrationId, byStatus(status)]]),
    });
  }, [hasRows, tell, readSoon]);

  function setAndPersist(l: Layout) {
    setLayout(l);
    localStorage.setItem("em-dash-layout", l);
  }

  function showMore(after: string, isTop: boolean) {
    setIsAtTop(isTop);
    void more.run(() => watch(listMigrations({ after, limit: 100 })), (next) => {
      flushSync(() => append(next));
      document.getElementById(`open-${next.items[0]?.id}`)?.focus(); // the button is far below now, or gone
    });
  }

  const items = page?.items ?? [];
  const older = (isTop: boolean) => (
    <>
      {more.error && isAtTop === isTop ? <ErrorAlert {...errorAlertProps(more.error)} /> : null}
      {page?.nextAfter ? (
        <Button type="button" variant="outline" size={isTop ? "sm" : "default"} aria-disabled={more.busy} onClick={() => showMore(page.nextAfter!, isTop)}>
          {more.busy ? "Loading…" : "Show older migrations"}
        </Button>
      ) : null}
    </>
  );
  return (
    <div ref={frame} tabIndex={-1} className="space-y-6 outline-none!" {...keepFocus}>
      {page ? null : error ? (
        <ErrorAlert {...errorAlertProps(error)} message={`The list of migrations could not be loaded. ${error.message}`}>
          <Button type="button" variant="outline" size="sm" aria-disabled={again.busy} onClick={() => void again.run(read)}>
            {again.busy ? "Loading…" : "Try again"}
          </Button>
        </ErrorAlert>
      ) : <Skeleton label="Loading migrations" />}
      {page && !hasRows ? <Welcome /> : null}
      {hasRows ? (
        <>
          <Announcer link={link} text={summary(items)} />
          <ReconnectingIndicator state={link} />
          <div className="flex items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
              <p className="text-sm text-fg-muted">
                {page.nextAfter ? `The newest ${count(items.length, "migration")}. Older ones may need you too.` : count(items.length, "migration")}
              </p>
              {older(true)}
            </div>
            <div className="flex rounded-[var(--radius)] border border-border" role="group" aria-label="Layout">
              {([["cards", LayoutGrid, "rounded-l-[5px]"], ["list", List, "rounded-r-[5px]"]] as const).map(([name, Icon, corners]) => (
                <button
                  key={name}
                  type="button"
                  aria-label={name === "cards" ? "Cards view" : "List view"}
                  aria-pressed={layout === name}
                  onClick={() => setAndPersist(name)}
                  className={`flex h-8 w-9 items-center justify-center ${corners} ${layout === name ? "bg-accent-subtle text-accent" : "text-fg-muted hover:text-fg"}`}
                >
                  <Icon size={16} aria-hidden />
                </button>
              ))}
            </div>
          </div>
          {GROUPS.map(([name, statuses]) => {
            const jobs = items.filter((m) => statuses.includes(m.status));
            return jobs.length ? (
              <section key={name}>
                <h2 className="mb-2 font-semibold">{page.nextAfter ? name : `${name} (${jobs.length.toLocaleString()})`}</h2>
                <ul
                  className={layout === "cards"
                    ? "grid gap-[var(--grid-gap)] md:grid-cols-2"
                    : "divide-y divide-border rounded-[var(--radius)] border border-border"}
                >
                  {jobs.map((m) => <Job key={m.id} m={m} layout={layout} isLost={link === "reconnecting"} />)}
                </ul>
              </section>
            ) : null;
          })}
          {older(false)}
        </>
      ) : null}
    </div>
  );
}

function Job({ m, layout, isLost }: { m: Migration; layout: Layout; isLost: boolean }) {
  const { to, label, variant } = actionFor(m);
  const now = howFar(m);
  // The number is of what was counted so far, and a full bar looks like a permission to delete the old mailbox.
  const far = !now || isLive(m) ? now : { percent: null, share: null, text: m.status === "Failed" ? "The run stopped before its end" : now.text };
  const who = (
    <div id={`job-${m.id}`} className="min-w-0 [overflow-wrap:anywhere]">
      <p className="font-medium">{nameOf(m)}</p>
      <p className="mt-0.5 text-xs text-fg-muted">
        {m.from && m.to ? `${providerName(m.from)} → ${providerName(m.to)}` : "Providers not chosen yet"}, created {timeOf(m.createdAt)}
      </p>
    </div>
  );
  const chip = <StatusChip status={m.status} mode={m.mode} cancelling={m.cancelling} />;
  const open = (
    <Link id={`open-${m.id}`} to={to} aria-describedby={`job-${m.id}`} className={buttonVariants({ variant, size: "sm" })}>{label}</Link>
  );
  const words = far ? (
    <>
      {far.share ? <p>{far.share}</p> : null}
      {!far.share || m.progress?.failed ? <p>{far.text}</p> : null}
    </>
  ) : null;
  const paused = m.status === "Paused" && !m.cancelling ? <p>Nothing is copied until you press Resume.</p> : null;
  if (layout === "list") {
    return (
      <li className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-4 py-3 md:grid md:grid-cols-[1fr_11rem] xl:grid-cols-[1fr_13rem_11rem_10rem]">
        <div className="basis-full">{who}</div>
        <div className="text-sm text-fg-muted empty:max-md:hidden md:max-xl:row-start-2">{words}{paused}</div>
        {chip}
        <div className="md:justify-self-end md:max-xl:col-start-2 md:max-xl:row-start-1">{open}</div>
      </li>
    );
  }
  return (
    <li className="relative flex flex-col gap-3 overflow-hidden rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] shadow-sm transition-colors hover:border-border-strong">
      <span aria-hidden className={`absolute inset-y-0 left-0 w-1 ${statusBar(m)}`} />
      <div className="space-y-1">{who}{chip}</div>
      {far ? (
        <div className="space-y-1.5">
          {far.percent === null ? null : <ProgressBar {...far} percent={far.percent} />}
          <div className="flex flex-wrap justify-between gap-x-3 text-xs text-fg-muted">
            {words}
            {m.progress?.msgPerMin && !isLost ? <p>{count(m.progress.msgPerMin, "message")} a minute</p> : null}
          </div>
        </div>
      ) : null}
      {paused ? <div className="text-sm">{paused}</div> : null}
      <div className="mt-auto flex justify-end pt-1">{open}</div>
    </li>
  );
}
