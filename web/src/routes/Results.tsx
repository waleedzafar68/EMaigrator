import { useEffect, useId, useMemo, useRef, useState } from "react";
import { Link, Navigate, useParams } from "react-router-dom";
import { AlertTriangle, Check, Download, HelpCircle } from "lucide-react";
import { ApiError } from "../api/client";
import { getMailboxes, getMigration, getResults, reportUrl } from "../api/migrations";
import type { Explained, MailboxProgress, Migration, Results as ResultsData } from "../api/types";
import { Announcer } from "../components/Announcer";
import { ErrorAlert, ExplainedAlert } from "../components/ErrorAlert";
import { ProviderRoute } from "../components/ProviderRoute";
import { errorAlertProps } from "../components/states/fromApiError";
import { ReconnectingIndicator } from "../components/states/ReconnectingIndicator";
import { Skeleton } from "../components/states/Skeleton";
import { StatusChip, statusText } from "../components/StatusChip";
import { Button } from "../components/ui/button";
import { useKeepFocus } from "../lib/useKeepFocus";
import { useTitle } from "../lib/useTitle";
import { count, formatElapsed, localDay, nameOf, repaired, some } from "../wizard/format";
import { isLive, isOpen } from "../wizard/ResumeStep";
import { hasLimits, ScopeLines } from "../wizard/ScopeLines";
import { headingOf, NO_DATA } from "../wizard/StepRun";
import { useRun } from "../wizard/useRun";
import { MessageLog } from "./AuditTable";
import { FailureList } from "./FailureList";
import { FolderTable, pathText } from "./FolderTable";
import { needsNewJob, NewJobInstead, RunAgain, type RunAgainProps } from "./RunAgain";

const clockOf = (time: string) => new Date(time).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });

/** What the last run has done. */
interface Outcome { job: Migration; mailboxes: MailboxProgress[]; results: ResultsData }

/** Each job has a page of its own, so nothing of the job before is shown or clicked. */
export function Results() {
  const { id = "" } = useParams();
  return <JobResults key={id} id={id} />;
}

function JobResults({ id }: { id: string }) {
  const [first, setFirst] = useState<Migration | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let active = true;
    getMigration(id).then(
      (job) => { if (active) setFirst(job); },
      (failure: unknown) => { if (active) setError(failure); }, // 401 redirects globally; show anything else
    );
    return () => { active = false; };
  }, [id, attempt]);

  if (error instanceof ApiError && error.status === 404) {
    return (
      <ErrorAlert message="This migration does not exist or belongs to someone else.">
        <Link to="/" className="text-accent-hover underline">Go to your migrations</Link>
      </ErrorAlert>
    );
  }
  if (error) return <Unread error={error} retry={() => { setError(null); setAttempt((n) => n + 1); }} />;
  if (!first) return <Skeleton label="Loading the results" />;
  if (isOpen(first) || first.status === "PreFlight") return <Navigate to={`/migrations/${id}`} replace />;
  return <Page first={first} />;
}

const Unread = ({ error, retry }: { error: unknown; retry: () => void }) => (
  <ErrorAlert {...errorAlertProps(error)}>
    <Button type="button" variant="outline" size="sm" onClick={retry}>Try again</Button>
  </ErrorAlert>
);

function useOutcome({ id, status, finishedAt, dataDeletedAt }: Migration, isWanted: boolean) {
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  // The status differs when a new run began since. And the page can miss a whole run: its line was cut, or its tab was hidden. The times are not compared for being the same, because the
  // page does not know when a run ended until it reads the job.
  const old = outcome?.job;
  const isOld = old && (old.status !== status || Date.parse(old.finishedAt ?? "") < Date.parse(finishedAt ?? "") || (dataDeletedAt && !old.dataDeletedAt));
  if ((!isWanted || isOld) && (outcome || error)) {
    setOutcome(null);
    setError(null);
  }
  useEffect(() => {
    if (!isWanted) return;
    let active = true;
    // The job first: beside a job that is newer, the result of the run before would pass for that of the last one.
    getMigration(id).then(async (job) => [job, ...await Promise.all([getMailboxes(id), getResults(id)])] as const).then(
      ([job, mailboxes, results]) => {
        if (!active) return;
        setOutcome({ job, mailboxes, results });
        setError(null);
      },
      (failure: unknown) => { if (active) setError(failure); },
    );
    return () => { active = false; };
  }, [id, status, finishedAt, dataDeletedAt, isWanted, attempt]);
  return { outcome, error, retry: () => { setError(null); setAttempt((n) => n + 1); } };
}

function Page({ first }: { first: Migration }) {
  const { job, mailboxes, link, look, isDoubted } = useRun(first);
  const isRunning = isLive(job);
  const hasRun = job.status !== "Cancelled" || job.startedAt !== null;
  const { outcome: read, error, retry } = useOutcome(job, !isRunning && hasRun);
  // The stream tells the end of a run without its time, and without the secrets that went with it.
  const outcome = useMemo(() => (isDoubted ? null : read && withAdvice(job.finishedAt ? { ...read, job } : read)), [read, job, isDoubted]);
  const isNone = outcome !== null && hasNothing(outcome);
  // The server calls a run complete that has done its work, also when it left something open.
  const isShort = outcome !== null && job.status === "Completed" && !isSafe(outcome);
  const shown: Migration = isShort ? { ...job, status: "Partial" } : job;
  const isUnknown = outcome === null && job.status === "Completed";
  const title = useRef<HTMLHeadingElement>(null);
  const keepFocus = useKeepFocus(title);
  const heading = isNone ? "Nothing was copied" : isUnknown ? `${job.mode === "reconcile" ? "Check and repair" : "Copy"} ended` : headingOf(shown);
  useTitle(`${isNone || isUnknown ? heading : statusText(shown)}: ${nameOf(job)}`);
  useEffect(() => { title.current?.focus(); }, []);

  const { from, to } = job.connections;
  const sources = useMemo(() => (mailboxes.length > 1 ? new Map(mailboxes.map(({ id, source }) => [id, source])) : null), [mailboxes]);
  const isDeleted = Boolean(job.dataDeletedAt);
  return (
    <div className="max-w-[1000px] space-y-8" {...keepFocus}>
      <Announcer link={link} text={outcome ? `${heading}. ${verdictOf(outcome)}` : `${heading}.`} />
      <div className="space-y-4">
        <div>
          <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
            <h2 ref={title} tabIndex={-1} className="text-[length:var(--fs-h1)] font-semibold outline-none!">{heading}</h2>
            {isShort || isUnknown ? null : <StatusChip status={job.status} mode={job.mode} cancelling={job.cancelling} />}
          </div>
          <div className="mt-1 text-sm text-fg-muted [overflow-wrap:anywhere]">
            <ProviderRoute from={job.from} to={job.to} />
            <p>
              {job.isBatch || !from || !to ? count(job.mailboxCount, "mailbox") : `${from.settings.accountEmail} to ${to.settings.accountEmail}`}
              {sources && hasRun && !isRunning ? <>{" "}<Link to={`/migrations/${job.id}/run`} className="text-accent-hover underline">See each mailbox</Link></> : null}
            </p>
            {outcome?.results.durationSeconds == null ? null : <p>Took {formatElapsed(outcome.results.durationSeconds)}</p>}
          </div>
        </div>
        <ReconnectingIndicator state={link} />
        {isRunning ? (
          <p>
            {job.status === "Paused" && !job.cancelling ? "This run is paused." : "This run is still going on."} The results are ready when it ends.{" "}
            <Link to={`/migrations/${job.id}/run`} className="text-accent-hover underline">See how far it is</Link>
          </p>
        ) : !hasRun ? (
          <p>
            Nothing was copied. To copy this mail, start a new migration.{" "}
            <Link to="/migrations/new" className="text-accent-hover underline">Start a new migration</Link>
          </p>
        ) : outcome ? <Verdict {...outcome} sources={sources} />
          : error ? <Unread error={error} retry={retry} />
          : <Skeleton label="Loading the results" />}
      </div>

      {outcome ? <Details {...outcome} sources={sources} onRefused={look} /> : null}
      {outcome && !isDeleted ? <Downloads id={job.id} deletesAt={outcome.results.logDeletesAt} /> : null}
      {hasRun && !isDeleted ? (
        <MessageLog job={job} sources={sources} missing={outcome ? missingOf(outcome.results) : 0} isProven={outcome !== null && isProven(outcome.results)} />
      ) : null}
    </div>
  );
}

const isSource = (error: Explained | null) => error?.code === "SOURCE_CHANGED";
/** The filters of the job fit no folder, so another run would copy nothing either. */
const isEmpty = ({ job, results }: Outcome) => job.status === "Completed" && !job.dataDeletedAt && results.matched === null && !results.folders.length;
/** The same after the deletion, which leaves no folder to tell it from an empty mailbox. */
const hasNothing = (outcome: Outcome) =>
  isEmpty(outcome) || (outcome.job.dataDeletedAt !== null && outcome.job.status === "Completed" && !outcome.results.counts.total);
const isSafe = ({ job, mailboxes, results }: Outcome) =>
  results.matched === true || (job.dataDeletedAt !== null && job.status === "Completed" && results.counts.total > 0 && mailboxes.every(({ error }) => !error));
/** The check has found every copy that the log names. */
const isProven = ({ matched, folders, counts }: ResultsData) =>
  matched !== null && folders.reduce((sum, { destFound }) => sum + (destFound ?? 0), 0) === counts.migrated + counts.skipped;
/** A job that cannot run again shows what went wrong without the advice, which is mostly to run it again. */
function withAdvice(outcome: Outcome): Outcome {
  const { job, mailboxes, results } = outcome;
  if (!job.dataDeletedAt && !needsNewJob(job)) return outcome;
  const bare = <T extends { error: Explained | null }>(row: T): T => (row.error ? { ...row, error: { ...row.error, suggestion: "" } } : row);
  return { job, mailboxes: mailboxes.map(bare), results: { ...results, folders: results.folders.map(bare), failures: results.failures.map(bare) } };
}
const missingOf = ({ folders }: ResultsData) => folders.reduce((sum, { destMissing }) => sum + (destMissing ?? 0), 0);

/** Whether all mail arrived, in one sentence. */
function verdictOf({ job, mailboxes, results }: Outcome): string {
  const { matched, folders } = results;
  if (job.dataDeletedAt) return `The records of this migration were deleted on ${localDay(job.dataDeletedAt)}.`;
  if (matched) return "Every message that this migration covers is at the destination.";
  if (matched === false) return mailboxes.length > 1 ? "Not every mailbox matches yet." : "The two mailboxes do not match yet.";
  const refused = folders.filter(({ error }) => error);
  if (refused.length) {
    const of = new Map(mailboxes.map(({ id, source }) => [id, source]));
    const names = refused.map(({ mailboxId, source }) => pathText(source) + (of.size > 1 ? ` (${of.get(mailboxId)})` : ""));
    return `Not complete: ${names.length === 1 ? `the folder ${names[0]} could not be read at the source` : `these folders could not be read at the source: ${some(names)}`}.`;
  }
  if (isEmpty({ job, mailboxes, results })) return "No folder was in the scope of this migration.";
  return "Not checked: not every folder was compared.";
}

/** In a batch: mailboxes that ended well because the folder lists fit none of their folders. */
function untouchedOf({ job, mailboxes, results: { folders } }: Outcome) {
  if (mailboxes.length < 2 || job.dataDeletedAt || !folders.length) return null;
  const names = mailboxes.filter(({ id, status }) => status === "Completed" && !folders.some(({ mailboxId }) => mailboxId === id)).map(({ source }) => source);
  if (!names.length) return null;
  return names.length === 1 ? `${names[0]} has no folder that this migration covers, so nothing was copied from it.`
    : `${count(names.length, "mailbox")} have no folder that this migration covers, so nothing was copied from them: ${some(names)}.`;
}

type Sources = { sources: Map<string, string> | null };

function Verdict({ sources, ...outcome }: Outcome & Sources) {
  const { job, mailboxes, results } = outcome;
  const { matched, checkedAt, counts, folders } = results;
  const isDeleted = Boolean(job.dataDeletedAt);
  const missing = missingOf(results);
  const changed = mailboxes.find(({ error }) => isSource(error))?.error;
  const waiting = mailboxes.filter(({ startedAt }) => !startedAt).length;
  const [Icon, cls] = isDeleted ? [HelpCircle, "text-fg-muted"] as const : matched ? [Check, "text-success"] as const : [AlertTriangle, "text-warning"] as const;
  const reasons = isDeleted || matched ? [] : [
    counts.failed ? `${count(counts.failed, "message")} could not be copied.` : null,
    missing ? `${count(missing, "message")} ${missing === 1 ? "was copied and is" : "were copied and are"} not at the destination any more.${needsNewJob(job) ? "" : ` Check and repair copies ${missing === 1 ? "it" : "them"} again.`}` : null,
    changed ? `${changed.diagnosis} ${changed.suggestion}`.trim() : null,
    waiting ? `${count(waiting, "mailbox")} ${waiting === 1 ? "was" : "were"} not started in this run.` : null,
  ].filter((text) => text !== null);
  const untouched = untouchedOf(outcome);
  return (
    <div className="flex items-start gap-3 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)]">
      <Icon size={20} aria-hidden data-verdict={isDeleted ? "deleted" : String(matched)} className={`mt-0.5 shrink-0 ${cls}`} />
      <div className="min-w-0 space-y-2 [overflow-wrap:anywhere]">
        <p className="text-[length:var(--fs-h2)] leading-snug font-semibold">{verdictOf(outcome)}</p>
        {isDeleted ? <p>The numbers below stay, but nobody can say any more whether the mailboxes match. The mail itself was not touched.</p> : null}
        {reasons.length ? <ul className="list-disc space-y-1 pl-5">{reasons.map((text) => <li key={text}>{text}</li>)}</ul> : null}
        {untouched ? <p>{untouched}</p> : null}
        {hasLimits(job) ? (
          <div>
            <p>This migration was set to copy only a part of the mail. This page says nothing about the rest. Check it before you delete the old mailbox.</p>
            <div className="mt-1 text-sm text-fg-muted"><ScopeLines {...job} /></div>
          </div>
        ) : null}
        {isSafe(outcome) ? null : (
          <p>
            Keep the old {sources ? "mailboxes" : "mailbox"} for now.{" "}
            {isEmpty(outcome) ? <>To copy mail, choose other folders in a new migration. <Link to="/migrations/new" className="text-accent-hover underline">Start a new migration</Link></> : (
              <a
                href="#run-again" className="text-accent-hover underline"
                onClick={(event) => {
                  event.preventDefault(); // the address stays as it is
                  // First why, then what to do.
                  ["what-went-wrong", "why-failed", "run-again"].map((id) => document.getElementById(id)).find((heading) => heading)?.focus();
                }}
              >
                See what to do next
              </a>
            )}
          </p>
        )}
        {matched && !isDeleted ? <p className="text-sm">Only mail was copied. Contacts, calendars and mail rules are not part of it.</p> : null}
        {!checkedAt || isDeleted ? null : matched !== null ? (
          <p className="text-sm text-fg-muted">
            Checked on {localDay(checkedAt)} at {clockOf(checkedAt)}. Mail that reached the old mailbox later is not in this result.
          </p>
        ) : folders.some(({ sourceCount, error }) => sourceCount !== null && !error) ? (
          <p className="text-sm text-fg-muted">The folders with numbers were compared on {localDay(checkedAt)} at {clockOf(checkedAt)} or later.</p>
        ) : null}
      </div>
    </div>
  );
}

function Details({ sources, onRefused, ...outcome }: Outcome & Sources & Pick<RunAgainProps, "onRefused">) {
  const { job, mailboxes, results } = outcome;
  const { counts, folders, failures } = results;
  const isDone = mailboxes.every(({ status }) => status === "Completed" || status === "Partial");
  const repairs = repaired(job);
  const missing = missingOf(results);
  const numbers: [string, number][] = [["Copied", counts.migrated], ["Already there", counts.skipped], ["Failed", counts.failed], ...(isDone ? [["Total", counts.total] as [string, number]] : [])];
  return (
    <>
      <section className="space-y-3">
        <h3 className="font-semibold">Messages</h3>
        <dl className="grid grid-cols-2 gap-3 sm:grid-cols-[repeat(auto-fit,minmax(8rem,1fr))]">
          {numbers.map(([label, value]) => (
            <div key={label} className="rounded-[var(--radius)] border border-border bg-surface px-3 py-2.5">
              <dt className="text-xs text-fg-muted">{label}</dt>
              <dd className="mono text-[length:var(--fs-h2)] font-semibold">{value.toLocaleString()}</dd>
            </div>
          ))}
        </dl>
        {repairs ? <p className="text-sm">{repairs}</p> : null}
        {/* The server does not say which run it was, so the second sentence also stands after a first one. */}
        {isDone ? null : <p className="text-sm">This run did not finish, so these numbers may not hold every message. They can also hold messages of an earlier run that this run did not look at.</p>}
        {missing ? <p className="text-sm">Copied and Already there also count the {count(missing, "message")} that {missing === 1 ? "is" : "are"} missing at the destination now.</p> : null}
      </section>
      <MailboxErrors {...outcome} />
      <FolderTable folders={folders} sources={sources} />
      <FailureList failures={failures} />
      {isEmpty(outcome) ? null : (
        <section className="space-y-4">
          <h3 id="run-again" tabIndex={-1} className="font-semibold outline-none!">{job.dataDeletedAt ? "Copy more mail" : "Run it again"}</h3>
          <Again job={job} isRepair={missing > 0} needsRun={!isSafe(outcome)} onRefused={onRefused} />
        </section>
      )}
    </>
  );
}

/** `isRepair`: copies are missing, and only a check and repair brings them back. `needsRun`: not all mail is known to be there. */
function Again({ job, isRepair, needsRun, onRefused }: { job: Migration; isRepair: boolean; needsRun: boolean } & Pick<RunAgainProps, "onRefused">) {
  /** From an answer to one of the buttons, so that the other does not ask for a secret that the server has taken. */
  const [answered, setAnswered] = useState<Migration | null>(null);
  if (job.dataDeletedAt) {
    return (
      <p className="text-sm">
        {job.status === "Completed" ? "The data of this migration was deleted, so it cannot run again. Create a new migration to copy new mail." : NO_DATA}{" "}
        <Link to="/migrations/new" className="text-accent-hover underline">Start a new migration</Link>
      </p>
    );
  }
  const now = answered ?? job;
  if (needsNewJob(now)) return <NewJobInstead />;
  const both = { job: now, onAnswer: setAnswered, onRefused };
  const goesOn = job.mode === "reconcile" && job.status !== "Completed"; // the rule of the server
  return (
    <div className="grid gap-6 md:grid-cols-2">
      <Choice
        {...both} action="rerun" label="Run again" isMain={!isRepair && needsRun}
        text={`Copies mail that is new and tries failed messages once more.${goesOn ? " It goes on with the check and repair." : ""}`}
      />
      <Choice
        {...both} action="reconcile" label="Check and repair" isMain={isRepair}
        text="Compares both mailboxes and copies mail that is missing at the destination. Mail that another tool copied also gets its missing attachments. If that tool put mail into a different folder, the mail is copied again."
      />
    </div>
  );
}

function Choice({ text, ...button }: { text: string } & Omit<RunAgainProps, "describedBy">) {
  const id = useId();
  return <div className="space-y-3"><p id={id} className="text-sm">{text}</p><RunAgain {...button} describedBy={id} /></div>;
}

/** Why mailboxes did not end well, one entry for each reason. What the verdict or the folder table says is left out. */
function MailboxErrors({ job, mailboxes, results }: Outcome) {
  const { matched, folders } = results;
  const isSaid = ({ id, error }: MailboxProgress) =>
    (!job.dataDeletedAt && matched !== true && isSource(error)) || (error?.code === "MISSING_AT_DESTINATION" && missingOf(results) > 0)
    || folders.some((folder) => folder.mailboxId === id && folder.error?.detail === error?.detail);
  const reasons = new Map<string, { error: Explained; sources: string[] }>();
  for (const box of mailboxes) {
    if (!box.error || isSaid(box)) continue;
    const reason = reasons.get(box.error.detail) ?? { error: box.error, sources: [] };
    reason.sources.push(box.source);
    reasons.set(box.error.detail, reason);
  }
  if (!reasons.size) return null;
  return (
    <section className="space-y-3">
      <h3 id="what-went-wrong" tabIndex={-1} className="font-semibold outline-none!">What went wrong</h3>
      <ul className="space-y-3">
        {[...reasons.values()].map(({ error, sources }) => (
          <li key={error.detail} className="space-y-1">
            {mailboxes.length > 1 ? <p className="text-sm font-medium [overflow-wrap:anywhere]">{some(sources)}</p> : null}
            <ExplainedAlert error={error} isQuiet />
          </li>
        ))}
      </ul>
    </section>
  );
}

const Downloads = ({ id, deletesAt }: { id: string; deletesAt: string | null }) => (
  <section className="space-y-2">
    <h3 className="font-semibold">Download the report</h3>
    <p className="flex flex-wrap gap-x-5 gap-y-1">
      {([["csv", "Report as a table (CSV)"], ["pdf", "Report to print (PDF)"]] as const).map(([format, text]) => (
        <a key={format} href={reportUrl(id, format)} className="inline-flex min-h-6 items-center gap-1.5 text-accent-hover underline">
          <Download size={14} aria-hidden /> {text}
        </a>
      ))}
    </p>
    {deletesAt ? <p className="text-sm text-fg-muted">The message log and the folder numbers are deleted on {localDay(deletesAt)}.</p> : null}
  </section>
);
