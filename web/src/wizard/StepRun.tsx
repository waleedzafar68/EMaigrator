import { Component, lazy, type ReactNode, Suspense, useEffect, useMemo, useRef, useState } from "react";
import { Link, Navigate } from "react-router-dom";
import { AlertTriangle, Pause, Play, RotateCcw, X } from "lucide-react";
import { cancel, pause, resume } from "../api/migrations";
import type { Explained, MailboxProgress, Migration } from "../api/types";
import { Announcer } from "../components/Announcer";
import { ErrorAlert, ExplainedAlert } from "../components/ErrorAlert";
import { ProgressBar } from "../components/ProgressBar";
import { ProviderRoute } from "../components/ProviderRoute";
import { errorAlertProps } from "../components/states/fromApiError";
import { ReconnectingIndicator } from "../components/states/ReconnectingIndicator";
import { StatusChip, statusText } from "../components/StatusChip";
import { buttonVariants, Button } from "../components/ui/button";
import { useKeepFocus } from "../lib/useKeepFocus";
import { useTitle } from "../lib/useTitle";
import { count, doneOf, howFar, nameOf, repaired, timeLeft } from "./format";
import { MailboxTable, RowLink, Waiting } from "./MailboxTable";
import { isLive, stepFor } from "./ResumeStep";
import { useRun } from "./useRun";
import { useWizard } from "./useWizard";

const ThroughputChart = lazy(() => import("./ThroughputChart"));

const CANCELLING = "Messages being copied now are finished first. Then the run stops.";

/** The server refuses another run then. */
export const NO_DATA = "The records of this migration were deleted, so it cannot run again. Create a new migration to copy the rest.";

/** Without the advice, which is mostly to run it again: a job with deleted records never does. */
export const bare = <T extends { error: Explained | null }>(row: T): T => (row.error ? { ...row, error: { ...row.error, suggestion: "" } } : row);

/** How a run ended, and what to do next. */
function endOf({ status, startedAt, progress, dataDeletedAt }: Migration): [heading: string, next: string] | null {
  const next = (text: string) => (dataDeletedAt ? NO_DATA : text);
  switch (status) {
    case "Completed": return ["finished", dataDeletedAt
      ? "The records of this migration were deleted, so the results no longer show the numbers of each folder."
      : "Open the results and compare the number of messages in each folder before you stop using the old mailbox."];
    case "Partial": return ["ended: some mail may be missing", `Keep the old mailbox for now. ${next("The results show what is missing and why. There you can run it again.")}`];
    // "In this run": the page does not know whether an earlier one has copied something.
    case "Failed": return ["failed", progress?.migrated || progress?.skipped || progress?.reconcile?.backfilled
      ? `The mail that was copied stays. ${next("Correct the problem first, then run it again from the results. Mail that is already there is not copied twice.")}`
      : `Nothing was copied in this run. ${next("Correct the problem first, then run it again from the results.")}`];
    case "Cancelled": return ["cancelled", startedAt
      ? `The mail that was copied stays. The rest was not copied, so keep the old mailbox. ${next("You can run it again from the results.")}`
      : "Nothing was copied. To copy this mail, start a new migration."];
    default: return null;
  }
}

export function headingOf(job: Migration) {
  const isRepair = job.mode === "reconcile";
  const what = isRepair ? "Check and repair" : "Copy";
  if (job.cancelling) return `${what} is being cancelled`;
  if (job.status === "Paused") return `${what} paused`;
  const end = endOf(job);
  if (end) return `${what} ${end[0]}`;
  return isLive(job) ? `${isRepair ? "Checking and repairing" : "Copying"} your mail` : job.status;
}

/** What a person who wants to leave has to know. */
function noteOf({ status, mode, cancelling }: Migration, isPausing: boolean, isLost: boolean) {
  if (cancelling) return "You can close this page. The run stops by itself.";
  if (isPausing) return "You can close this page.";
  if (status === "Paused") return "Nothing more is copied until you press Resume. You can close this page.";
  if (isLost) return "You can close this page. Closing it does not stop the run.";
  return `You can close this page. ${mode === "reconcile" ? "The check" : "Copying"} continues without it.`;
}

export function StepRun() {
  const { migration, setMigration } = useWizard();
  const { job, mailboxes: read, link, act, busy, error, forget } = useRun(migration);
  const mailboxes = useMemo(() => (job.dataDeletedAt ? read.map(bare) : read), [read, job.dataDeletedAt]);
  const { status, mode, isBatch, progress, cancelling, connections: { from, to } } = job;
  const [isAsking, setIsAsking] = useState(false);
  // Not read from the status: an event can change it before the answer is there.
  const [pressed, setPressed] = useState("");
  const title = useRef<HTMLHeadingElement>(null);
  const keepFocus = useKeepFocus(title);

  // The steps above are those of the other mode when a new run has it.
  useEffect(() => { if (mode !== migration.mode) setMigration(job); }, [mode, migration.mode, job, setMigration]);

  const isRunning = isLive(job);
  const hasControls = isRunning && !cancelling;
  if (isAsking && !hasControls) setIsAsking(false);
  // What was asked and refused in a run goes with it.
  const run = isRunning && job.startedAt;
  const [lastRun, setLastRun] = useState(run);
  if (run !== lastRun) {
    setLastRun(run);
    setIsAsking(false);
    forget();
  }
  const isLost = link === "reconnecting";
  const goesOn = status === "Running" && !cancelling;

  const open = mailboxes.filter((box) => box.status === "Pending" || box.status === "Running");
  const failed = mailboxes.filter((box) => box.status === "Failed");
  const withFailed = mailboxes.filter((box) => box.status === "Partial" && box.failed);
  // Then the total is that of the plan, and does not grow when a mailbox is counted.
  const hasEstimate = isRunning && mode === "migrate" && !!progress && progress.total > mailboxes.reduce((sum, box) => sum + box.total, 0);
  const uncounted = isRunning && progress?.total && !hasEstimate ? open.filter((box) => box.total === 0).length : 0;
  // Not only while it runs: a mailbox that failed or was cancelled before its count is in no percentage.
  const isPart = isBatch && status !== "Completed" && !!progress?.total && !hasEstimate && mailboxes.some((box) => box.total === 0 && box.status !== "Completed");
  const finished = `${mailboxes.filter((box) => box.status === "Completed").length.toLocaleString()} of ${count(mailboxes.length, "mailbox")} finished`;

  const heading = headingOf(job);
  const end = endOf(job);
  const wasLate = status === "Cancelled" && mailboxes.length > 0 && mailboxes.every((box) => box.status === "Completed");
  const far = howFar(job);
  useTitle(`${statusText(job)}: ${nameOf(job)}`);

  if (stepFor(job) !== "run" && !end) return <Navigate to={`/migrations/${job.id}/${stepFor(job)}`} replace />;

  const spoken = far?.percent == null || !isRunning ? "" : isPart ? ` ${finished}.` : ` ${Math.floor(far.percent / 10) * 10} percent.`;
  const waitsUntil = isBatch ? null : mailboxes[0]?.throttledUntil;
  const slow = (time: string | null) => (
    <p className="flex items-start gap-2 text-sm">
      <RotateCcw size={16} aria-hidden className="mt-0.5 shrink-0 text-throttled" />
      The mail server told us to {time ? `wait until ${time}` : `slow down${isBatch ? " for some mailboxes" : ""}`}. {mode === "reconcile" ? "The work" : "Copying"} continues by itself{time ? " then" : ""}. You do not need to do anything.
    </p>
  );
  const repairs = repaired(job);
  const rate = progress?.msgPerMin.toLocaleString();
  const numbers = progress && [
    ["Copied", progress.migrated],
    ["Already there", progress.skipped],
    ["Failed messages", progress.failed],
    ...(isRunning && !isLost ? [["Messages a minute", goesOn && !progress.msgPerMin && job.startedAt
      // Not 0: it looks like a standstill beside the first messages.
      ? <Waiting key={job.startedAt} until={new Date(Date.parse(job.startedAt) + 60_000).toISOString()}>{(time) => (time ? "Measuring…" : rate)}</Waiting>
      : rate]] : []),
  ] as [string, ReactNode][];

  return (
    <div className="space-y-5" {...keepFocus}>
      <Announcer link={link} text={cancelling ? CANCELLING : `${heading}.${spoken}`} />
      <div>
        <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
          <h2 ref={title} tabIndex={-1} className="text-[length:var(--fs-h1)] font-semibold">{heading}</h2>
          <StatusChip status={status} mode={mode} cancelling={cancelling} />
        </div>
        <div className="mt-1 text-sm text-fg-muted [overflow-wrap:anywhere]">
          <ProviderRoute from={job.from} to={job.to} />
          <p>{isBatch || !from || !to ? count(job.mailboxCount, "mailbox") : `${from.settings.accountEmail} to ${to.settings.accountEmail}`}</p>
        </div>
      </div>

      <ReconnectingIndicator state={link} />
      {cancelling ? <p className="text-sm">{CANCELLING}</p> : null}
      {end ? (
        <div className="space-y-3">
          {status === "Failed" ? <Reason failed={failed} /> : null}
          <p className="text-sm">{wasLate ? `Every mailbox had ended when the cancel arrived.${job.dataDeletedAt ? "" : " The results show whether everything is there."}` : end[1]}</p>
          {stepFor(job) === "results" || status === "Cancelled" ? <Link to={`/migrations/${job.id}/results`} className={buttonVariants()}>See the results</Link> : null}
        </div>
      ) : null}

      {progress && far ? (
        <div className="flex flex-col gap-3 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] shadow-sm">
          <div className="flex flex-wrap items-end justify-between gap-x-3 gap-y-1">
            {far.percent === null ? <span className="text-[length:var(--fs-h2)] font-semibold">{far.text}</span>
              : isPart ? <span className="text-[length:var(--fs-h2)] font-semibold">{finished}</span>
              : <span className="mono text-[length:var(--fs-display)] font-semibold leading-none">{far.percent}%</span>}
            <span className="text-sm text-fg-muted">{isPart ? far.share : isLost ? null : timeLeft(job)}</span>
          </div>
          {far.percent === null ? null : <ProgressBar {...far} percent={far.percent} />}
          <div className="flex flex-wrap justify-between gap-x-3 text-sm text-fg-muted empty:hidden">
            {far.percent === null ? null : <span>{far.text}</span>}
            {progress.reconcile && (far.percent !== null || status === "Partial") ? <span>{doneOf(progress).toLocaleString()} of {count(progress.total, "message")}</span> : null}
          </div>
          {uncounted ? (
            <p className="text-sm">
              {uncounted.toLocaleString()} of {count(mailboxes.length, "mailbox")} {uncounted === 1 ? "is" : "are"} not counted yet. The total grows when their copy starts.
            </p>
          ) : null}
          {isRunning && isBatch && failed.length ? (
            <p className="flex items-start gap-2 text-sm">
              <AlertTriangle size={16} aria-hidden className="mt-0.5 shrink-0 text-warning" />
              <span>
                {failed.length === 1 ? <>1 mailbox failed: <RowLink id={failed[0].id}>{failed[0].source}</RowLink>.</>
                  : <><RowLink id={failed[0].id}>{count(failed.length, "mailbox")}</RowLink> failed.</>}
                {goesOn && open.length ? " The other mailboxes go on." : ""} You can correct {failed.length === 1 ? "it" : "them"} when this run has ended.
              </span>
            </p>
          ) : null}
          {isRunning && isBatch && withFailed.length ? (
            <p className="flex items-start gap-2 text-sm">
              <AlertTriangle size={16} aria-hidden className="mt-0.5 shrink-0 text-warning" />
              <span>
                {withFailed.length === 1 ? <>1 mailbox has messages that failed: <RowLink id={withFailed[0].id}>{withFailed[0].source}</RowLink>.</>
                  : <><RowLink id={withFailed[0].id}>{count(withFailed.length, "mailbox")}</RowLink> have messages that failed.</>}
              </span>
            </p>
          ) : null}
          {goesOn && progress.throttled ? (waitsUntil ? <Waiting key={waitsUntil} until={waitsUntil}>{slow}</Waiting> : slow(null)) : null}
        </div>
      ) : null}

      {numbers ? (
        <dl className="grid grid-cols-2 gap-3 sm:grid-cols-[repeat(auto-fit,minmax(8rem,1fr))]">
          {numbers.map(([label, value]) => (
            <div key={label} className="flex flex-col justify-between rounded-[var(--radius)] border border-border bg-surface px-3 py-2.5">
              <dt className="text-xs text-fg-muted">{label}</dt>
              <dd className="mono text-sm">{typeof value === "number" ? value.toLocaleString() : value}</dd>
            </div>
          ))}
        </dl>
      ) : null}
      {repairs ? <p className="text-sm">{repairs}</p> : null}

      {isRunning ? (
        // The rest of a double click lands on a text and would take the focus from the button that got it.
        <div className="space-y-2" onMouseDown={(event) => { if (event.detail > 1) event.preventDefault(); }}>
          {hasControls ? <Controls isPaused={status === "Paused"} {...{ act, busy, pressed, setPressed, isAsking, setIsAsking }} /> : null}
          {isAsking ? null : <p className="text-sm text-fg-muted max-sm:min-h-10">{noteOf(job, busy && pressed === "Pausing…", isLost)}</p>}
        </div>
      ) : null}

      {error && isRunning && (hasControls || error.status) ? <ErrorAlert {...errorAlertProps(error)} /> : null}

      {mailboxes.length ? <MailboxTable job={job} mailboxes={mailboxes} /> : (
        <p className="text-sm text-fg-muted">The mailboxes are not here yet. This page goes on asking.</p>
      )}

      {/* Below the buttons, which would move away under the mouse. */}
      {isRunning ? <RateChart progress={progress} isLost={isLost} /> : null}
    </div>
  );
}

/** Why a run has failed. The server has a reason for each mailbox, and none for the run. */
function Reason({ failed }: { failed: MailboxProgress[] }) {
  const reasons = failed.flatMap((box) => box.error ?? []);
  if (!reasons.length) return null;
  const isSame = reasons.every(({ code }) => code === reasons[0].code) || reasons.every(({ diagnosis }) => diagnosis === reasons[0].diagnosis);
  if (isSame) return <ExplainedAlert error={reasons[0]} />;
  return (
    <ErrorAlert message={<>The mailboxes failed for different reasons. <RowLink id={failed[0].id}>The table</RowLink> shows the reason for each.</>} />
  );
}

function Controls({ isPaused, act, busy, pressed, setPressed, isAsking, setIsAsking }: {
  isPaused: boolean;
  act: ReturnType<typeof useRun>["act"];
  busy: boolean;
  pressed: string;
  setPressed: (pressed: string) => void;
  isAsking: boolean;
  setIsAsking: (isAsking: boolean) => void;
}) {
  const button = (press: () => void) => ({
    type: "button" as const,
    "aria-disabled": busy,
    // A held Enter clicks again and again.
    onKeyDown: (event: React.KeyboardEvent) => { if (event.repeat && event.key === "Enter") event.preventDefault(); },
    onClick: (event: React.MouseEvent<HTMLButtonElement>) => {
      if (event.detail > 1 || busy) return; // the rest of a double click would press what took the place of the button
      event.currentTarget.focus(); // Safari gives a clicked button none, so the next one would not get it either
      press();
    },
  });
  if (isAsking) {
    return (
      <div className="space-y-2" onKeyDown={(event) => { if (event.key === "Escape" && !busy) setIsAsking(false); }}>
        {/* As high as the note that it replaces, so that nothing below moves. */}
        <p id="cancel-question" className="text-sm max-sm:min-h-10">Cancel this run? Mail already copied stays. The rest is not copied.</p>
        <div className="flex flex-wrap gap-2">
          <Button data-heir="cancel" variant="destructive" {...button(() => void act(cancel).then(() => setIsAsking(false)))}>
            <X aria-hidden /> {busy ? "Cancelling…" : "Yes, cancel"}
          </Button>
          <Button id="go-back" data-heir="cancel" aria-describedby="cancel-question" variant="outline" {...button(() => setIsAsking(false))}>Go back</Button>
        </div>
      </div>
    );
  }
  return (
    <div className="flex flex-wrap gap-2">
      <Button
        variant="outline"
        {...button(() => {
          setPressed(isPaused ? "Resuming…" : "Pausing…");
          void act(isPaused ? resume : pause);
        })}
      >
        {isPaused ? <Play aria-hidden /> : <Pause aria-hidden />} {busy ? pressed : isPaused ? "Resume" : "Pause"}
      </Button>
      <Button id="cancel" data-heir="go-back" variant="outline" {...button(() => setIsAsking(true))}><X aria-hidden /> Cancel</Button>
    </div>
  );
}

/** The last 30 rates. Without its file, as after an update of the server, the page goes on without it. */
export function RateChart({ progress, isLost }: { progress: Migration["progress"]; isLost: boolean }) {
  const [samples, setSamples] = useState<{ t: number; rate: number }[]>([]);
  const [last, setLast] = useState(progress);
  if (progress !== last) {
    setLast(progress);
    if (progress) setSamples((all) => [...all, { t: (all.at(-1)?.t ?? 0) + 1, rate: progress.msgPerMin }].slice(-30));
  }
  if (isLost || samples.length < 2 || !samples.some(({ rate }) => rate)) return null;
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
