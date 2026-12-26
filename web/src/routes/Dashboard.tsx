import { useCallback, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { Link } from "react-router-dom";
import { ArrowRight, LayoutGrid, List } from "lucide-react";
import { type Link as StreamLink, openEvents } from "../api/events";
import { listMigrations } from "../api/migrations";
import type { Migration } from "../api/types";
import { Announcer } from "../components/Announcer";
import { ErrorAlert } from "../components/ErrorAlert";
import { ProgressBar } from "../components/ProgressBar";
import { ProviderRoute } from "../components/ProviderRoute";
import { errorAlertProps } from "../components/states/fromApiError";
import { ReconnectingIndicator } from "../components/states/ReconnectingIndicator";
import { Skeleton } from "../components/states/Skeleton";
import { statusBar, StatusChip, statusText } from "../components/StatusChip";
import { Button, buttonVariants } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { useReturn } from "../lib/useReturn";
import { useRows } from "../lib/useRows";
import { count, howFar, nameOf } from "../wizard/format";
import { stepFor } from "../wizard/ResumeStep";
import { byProgress, byStatus } from "../wizard/useRun";

type Layout = "cards" | "list";

const LABEL: Partial<Record<ReturnType<typeof stepFor>, string>> = { review: "Review", run: "View", results: "Results" };

function actionFor(m: Migration): { to: string; label: string } {
  if (m.status === "Draft") return { to: `/migrations/${m.id}`, label: "Resume" };
  return { to: `/migrations/${m.id}/${stepFor(m)}`, label: LABEL[stepFor(m)]! };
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
        EMaigrator copies a mailbox from one provider to another. Your source is never changed.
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
  const frame = useRef<HTMLDivElement>(null);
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
      const known = new Set(items.map((m) => m.id));
      const last = nextAfter ? items.at(-1)!.id : ""; // an older one comes with "Show more"
      if (changes.some(([id]) => !known.has(id) && id > last)) readSoon();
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

  function showMore(after: string) {
    void more.run(() => watch(listMigrations({ after, limit: 100 })), (next) => {
      flushSync(() => append(next));
      document.getElementById(`open-${next.items[0]?.id}`)?.focus(); // the button is far below now, or gone
    });
  }

  function retry() {
    frame.current?.focus(); // the button goes away
    void read();
  }

  const items = page?.items ?? [];
  return (
    <div ref={frame} tabIndex={-1} className="space-y-6 outline-none!">
      {page ? null : error ? (
        <ErrorAlert {...errorAlertProps(error)}>
          <Button type="button" variant="outline" size="sm" onClick={retry}>Try again</Button>
        </ErrorAlert>
      ) : <Skeleton label="Loading migrations" />}
      {page && !hasRows ? <Welcome /> : null}
      {hasRows ? (
        <>
          <Announcer link={link} text={summary(items)} />
          <ReconnectingIndicator state={link} />
          <div className="flex items-center justify-between gap-3">
            <p className="text-sm text-fg-muted">{page.nextAfter ? `The newest ${count(items.length, "migration")}` : count(items.length, "migration")}</p>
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
          <ul
            className={layout === "cards"
              ? "grid gap-[var(--grid-gap)] md:grid-cols-2"
              : "divide-y divide-border rounded-[var(--radius)] border border-border"}
          >
            {items.map((m) => <Job key={m.id} m={m} layout={layout} />)}
          </ul>
          {more.error ? <ErrorAlert {...errorAlertProps(more.error)} /> : null}
          {page.nextAfter ? (
            <Button type="button" variant="outline" aria-disabled={more.busy} onClick={() => showMore(page.nextAfter!)}>
              {more.busy ? "Loading…" : "Show more"}
            </Button>
          ) : null}
        </>
      ) : null}
    </div>
  );
}

function Job({ m, layout }: { m: Migration; layout: Layout }) {
  const { to, label } = actionFor(m);
  const far = howFar(m);
  const who = (
    <div className="min-w-0 [overflow-wrap:anywhere]">
      <ProviderRoute from={m.from} to={m.to} />
      <p id={`job-${m.id}`} className="mt-1 text-sm text-fg-muted">{nameOf(m)}</p>
    </div>
  );
  const chip = <StatusChip status={m.status} mode={m.mode} cancelling={m.cancelling} />;
  const open = (variant: "default" | "outline" | "ghost") => (
    <Link id={`open-${m.id}`} to={to} aria-describedby={`job-${m.id}`} className={buttonVariants({ variant, size: "sm" })}>{label}</Link>
  );
  if (layout === "list") {
    return (
      <li className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-4 py-3">
        <div className="basis-full md:flex-1 md:basis-0">{who}</div>
        {far ? <span className="mono w-12 text-right text-sm text-fg-muted">{far.percent}%</span> : null}
        {chip}
        {open("ghost")}
      </li>
    );
  }
  return (
    <li className="relative flex flex-col gap-3 overflow-hidden rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] shadow-sm transition-colors hover:border-border-strong">
      <span aria-hidden className={`absolute inset-y-0 left-0 w-1 ${statusBar(m.status)}`} />
      <div className="flex flex-wrap items-start justify-between gap-x-3 gap-y-1">
        {who}
        {chip}
      </div>
      {far ? (
        <div className="space-y-1.5">
          <ProgressBar value={far.percent} text={far.text} />
          <div className="flex flex-wrap justify-between gap-x-3 text-xs text-fg-muted">
            <span className="mono">{far.percent}%</span>
            {m.progress?.msgPerMin ? <span>{count(m.progress.msgPerMin, "message")} a minute</span> : null}
          </div>
        </div>
      ) : null}
      <div className="mt-auto flex justify-end pt-1">{open(label === "Resume" ? "default" : "outline")}</div>
    </li>
  );
}
