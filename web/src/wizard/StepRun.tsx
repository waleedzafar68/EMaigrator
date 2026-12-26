import { Component, lazy, type ReactNode, Suspense, useEffect, useRef, useState } from "react";
import { Link, Navigate } from "react-router-dom";
import { Pause, Play, RotateCcw, X } from "lucide-react";
import { cancel, pause, resume } from "../api/migrations";
import type { JobStatus, Migration } from "../api/types";
import { Announcer } from "../components/Announcer";
import { ErrorAlert } from "../components/ErrorAlert";
import { ProgressBar } from "../components/ProgressBar";
import { ProviderRoute } from "../components/ProviderRoute";
import { errorAlertProps } from "../components/states/fromApiError";
import { ReconnectingIndicator } from "../components/states/ReconnectingIndicator";
import { StatusChip, statusText } from "../components/StatusChip";
import { buttonVariants, Button } from "../components/ui/button";
import { useTitle } from "../lib/useTitle";
import { count, doneOf, howFar, nameOf, timeLeft } from "./format";
import { MailboxTable } from "./MailboxTable";
import { isLive, stepFor } from "./ResumeStep";
import { useRun } from "./useRun";
import { useWizard } from "./useWizard";

const ThroughputChart = lazy(() => import("./ThroughputChart"));

const SURE = "Really cancel? Copied mail stays.";
const CANCELLING = "Cancelling. Mail in progress ends first.";

const ENDS: Partial<Record<JobStatus, [heading: string, next: string]>> = {
  Completed: ["complete", "The results show each folder and how many messages it has."],
  Partial: ["ended: needs your decision", "Some mail was not copied. The results show what is missing and why."],
  Failed: ["failed", "The mail that was copied stays. The results show what is missing and why."],
  Cancelled: ["cancelled", "The mail that was copied stays. The rest was not copied."],
};

function headingOf({ status, mode, cancelling }: Migration) {
  const what = mode === "reconcile" ? "Check and repair" : "Copy";
  if (cancelling) return `${what} is being cancelled`;
  if (status === "Paused") return `${what} paused`;
  return ENDS[status] ? `${what} ${ENDS[status][0]}` : `${mode === "reconcile" ? "Checking and repairing" : "Copying"} your mail`;
}

export function StepRun() {
  const { migration, setMigration } = useWizard();
  const { job, mailboxes, link, act, busy, error } = useRun(migration);
  const { mode, progress, cancelling, connections: { from, to } } = job;
  const [isSure, setIsSure] = useState(false);
  const title = useRef<HTMLHeadingElement>(null);
  const hadFocus = useRef(false);

  // The steps above are those of the other mode when a new run has it.
  useEffect(() => { if (mode !== migration.mode) setMigration(job); }, [mode, migration.mode, job, setMigration]);

  const isRunning = isLive(job);
  const hasControls = isRunning && !cancelling;
  if (isSure && !hasControls) setIsSure(false);
  useEffect(() => {
    if (hasControls || !hadFocus.current) return;
    hadFocus.current = false;
    title.current?.focus();
  }, [hasControls]);

  // The server counts a mailbox when its copy starts, so the total of a batch grows.
  const uncounted = isRunning && progress?.total
    ? mailboxes.filter(({ status, total }) => total === 0 && (status === "Pending" || status === "Running")).length
    : 0;
  const heading = headingOf(job);
  const far = howFar(job);
  useTitle(`${statusText(job)}: ${nameOf(job)}`);

  if (stepFor(job) !== "run" && !ENDS[job.status]) return <Navigate to={`/migrations/${job.id}/${stepFor(job)}`} replace />;

  const tenth = far && isRunning ? ` ${Math.floor(far.percent / 10) * 10} percent.` : "";
  const numbers = progress && [
    ["Copied", progress.migrated],
    ...(progress.reconcile ? [["Attachments added", progress.reconcile.backfilled]] : []),
    ["Already there or skipped", progress.reconcile?.skipped ?? progress.skipped],
    ["Failed", progress.failed],
    ...(isRunning ? [["Messages a minute", progress.msgPerMin]] : []),
  ] as [string, number][];

  return (
    <div className="space-y-5">
      <Announcer link={link} text={isSure ? SURE : cancelling ? CANCELLING : `${heading}.${tenth}`} />
      <div>
        <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
          <h2 ref={title} tabIndex={-1} className="text-[length:var(--fs-h1)] font-semibold">{heading}</h2>
          <StatusChip status={job.status} mode={mode} cancelling={cancelling} />
        </div>
        <div className="mt-1 text-sm text-fg-muted [overflow-wrap:anywhere]">
          <ProviderRoute from={job.from} to={job.to} />
          <p>{job.isBatch || !from || !to ? count(job.mailboxCount, "mailbox") : `${from.settings.accountEmail} to ${to.settings.accountEmail}`}</p>
        </div>
      </div>

      <ReconnectingIndicator state={link} />
      {cancelling ? <p className="text-sm">{CANCELLING}</p> : null}
      {ENDS[job.status] ? (
        <div className="space-y-3">
          <p className="text-sm">{ENDS[job.status]![1]}</p>
          <Link to={`/migrations/${job.id}/results`} className={buttonVariants()}>See the results</Link>
        </div>
      ) : null}

      {progress && far ? (
        <div className="space-y-3 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] shadow-sm">
          <div className="flex flex-wrap items-end justify-between gap-x-3 gap-y-1">
            <span className="mono text-[length:var(--fs-display)] font-semibold leading-none">{far.percent}%</span>
            <span className="text-sm text-fg-muted">{uncounted ? null : timeLeft(job)}</span>
          </div>
          <ProgressBar value={far.percent} text={far.text} />
          <div className="flex flex-wrap justify-between gap-x-3 text-sm text-fg-muted">
            <span>{far.text}</span>
            {progress.reconcile ? <span>{doneOf(progress).toLocaleString()} of {count(progress.total, "message")}</span> : null}
          </div>
          {uncounted ? (
            <p className="text-sm">
              {uncounted.toLocaleString()} of {count(mailboxes.length, "mailbox")} {uncounted === 1 ? "is" : "are"} not counted yet. The total grows when their copy starts.
            </p>
          ) : null}
        </div>
      ) : null}

      {numbers ? (
        <dl className="grid grid-cols-2 gap-3 sm:grid-cols-[repeat(auto-fit,minmax(8rem,1fr))]">
          {numbers.map(([label, value]) => (
            <div key={label} className="flex flex-col justify-between rounded-[var(--radius)] border border-border bg-surface px-3 py-2.5">
              <dt className="text-xs text-fg-muted">{label}</dt>
              <dd className="mono text-sm">{value.toLocaleString()}</dd>
            </div>
          ))}
        </dl>
      ) : null}

      {hasControls ? (
        <div
          onFocus={() => { hadFocus.current = true; }}
          // The button of a window in the background is still the focus of its page.
          onBlur={(event) => { if (document.activeElement !== event.target) hadFocus.current = false; }}
        >
          <Controls status={job.status} act={act} busy={busy} isSure={isSure} setIsSure={setIsSure} />
        </div>
      ) : null}

      {error && (hasControls || error.status) ? <ErrorAlert {...errorAlertProps(error)} /> : null}
      {progress?.throttled ? (
        <p className="flex items-start gap-2 text-sm">
          <RotateCcw size={16} aria-hidden className="mt-0.5 shrink-0 text-throttled" />
          The mail server asks for a pause. The work goes on by itself.
        </p>
      ) : null}

      {mailboxes.length ? <MailboxTable job={job} mailboxes={mailboxes} /> : (
        <p className="text-sm text-fg-muted">The mailboxes are not here yet. This page goes on asking.</p>
      )}

      {/* Below the buttons, which would move away under the mouse. */}
      {isRunning ? <RateChart progress={progress} /> : null}

      {isRunning ? (
        <p className="text-sm text-fg-muted">
          {job.status === "Paused" ? "Nothing more is copied until you press Resume. You can close this page." : "You can close this page. The work goes on without it."}
        </p>
      ) : null}
    </div>
  );
}

function Controls({ status, act, busy, isSure, setIsSure }: {
  status: JobStatus;
  act: ReturnType<typeof useRun>["act"];
  busy: boolean;
  isSure: boolean;
  setIsSure: (isSure: boolean) => void;
}) {
  const [pressed, setPressed] = useState<"Pausing…" | "Resuming…" | "Cancelling…">("Pausing…");
  const isPaused = status === "Paused";
  const send = (text: typeof pressed, call: typeof pause) => {
    if (busy) return;
    setPressed(text);
    void act(call).then(() => setIsSure(false)); // not before, or the page would say that the copy goes on
  };
  const waiting = busy ? pressed : null;
  // A held Enter clicks again and again.
  const noRepeat = (event: React.KeyboardEvent) => { if (event.repeat && event.key === "Enter") event.preventDefault(); };
  return (
    <div className="flex flex-wrap gap-2">
      <Button
        type="button" variant="outline" aria-disabled={busy} onKeyDown={noRepeat}
        onClick={(event) => {
          if (event.detail > 1) return; // the rest of a double click would take the first one back
          if (isPaused) send("Resuming…", resume);
          else send("Pausing…", pause);
        }}
      >
        {isPaused ? <Play aria-hidden /> : <Pause aria-hidden />}
        {waiting && waiting !== "Cancelling…" ? waiting : isPaused ? "Resume" : "Pause"}
      </Button>
      <Button
        type="button" variant={isSure ? "destructive" : "outline"} aria-disabled={busy}
        onKeyDown={(event) => {
          noRepeat(event);
          if (event.key === "Escape") setIsSure(false);
        }}
        onBlur={() => setIsSure(false)}
        onClick={(event) => {
          if (event.detail > 1 || busy) return;
          event.currentTarget.focus(); // Safari gives a clicked button none, so nothing would take the first press back
          if (isSure) send("Cancelling…", cancel);
          else setIsSure(true);
        }}
      >
        <X aria-hidden /> {waiting === "Cancelling…" ? waiting : isSure ? SURE : "Cancel"}
      </Button>
    </div>
  );
}

/** The last 30 rates. Without its file, as after an update of the server, the page goes on without it. */
function RateChart({ progress }: { progress: Migration["progress"] }) {
  const [samples, setSamples] = useState<{ t: number; rate: number }[]>([]);
  const [last, setLast] = useState(progress);
  if (progress !== last) {
    setLast(progress);
    if (progress) setSamples((all) => [...all, { t: (all.at(-1)?.t ?? 0) + 1, rate: progress.msgPerMin }].slice(-30));
  }
  if (samples.length < 2) return null;
  return (
    <Optional>
      <figure className="rounded-[var(--radius)] border border-border bg-surface-raised p-3">
        <figcaption className="mb-1 text-xs text-fg-muted">Messages a minute</figcaption>
        <Suspense fallback={<div className="h-16" />}><ThroughputChart samples={samples} /></Suspense>
      </figure>
    </Optional>
  );
}

class Optional extends Component<{ children: ReactNode }, { isBroken: boolean }> {
  state = { isBroken: false };
  static getDerivedStateFromError() { return { isBroken: true }; }
  render() { return this.state.isBroken ? null : this.props.children; }
}
