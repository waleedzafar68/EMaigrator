import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Link, Navigate, useNavigate, useParams } from "react-router-dom";
import { AlertTriangle, Check, Download, Trash2 } from "lucide-react";
import { ApiError } from "../api/client";
import { getMailboxes, getMigration, getResults, reportUrl } from "../api/migrations";
import type { Explained, MailboxProgress, Migration, Results as ResultsData } from "../api/types";
import { Announcer } from "../components/Announcer";
import { Disclosure, ErrorAlert, ExplainedAlert } from "../components/ErrorAlert";
import { ProviderRoute } from "../components/ProviderRoute";
import { errorAlertProps } from "../components/states/fromApiError";
import { ReconnectingIndicator } from "../components/states/ReconnectingIndicator";
import { Skeleton } from "../components/states/Skeleton";
import { StatusChip, statusText } from "../components/StatusChip";
import { Button, buttonVariants } from "../components/ui/button";
import { folded } from "../lib/passwords";
import { useKeepFocus } from "../lib/useKeepFocus";
import { useTitle } from "../lib/useTitle";
import { count, day, formatElapsed, localDay, nameOf, repaired, some, timeOf } from "../wizard/format";
import { isLive, isOpen } from "../wizard/ResumeStep";
import { hasLimits, scopeLines } from "../wizard/ScopeLines";
import { bare, headingOf } from "../wizard/StepRun";
import { useRun } from "../wizard/useRun";
import { type AskAi, AskLocalAi, useAskAi } from "./AskLocalAi";
import { failedLabel, MessageLog } from "./AuditTable";
import { FailureList, isForHand, isToCompare, isTooLarge, NoteList, STAYS } from "./FailureList";
import { FolderTable, pathText } from "./FolderTable";
import { REFUSED_BY, refusedSides, RunAgain, type RunAgainProps, SECRETS } from "./RunAgain";
import { DeleteData } from "./DeleteData";
import { againLabel, canPassAgain, hasEnded, outsideText, SecondPass, SWITCH, switchTitle } from "./SecondPass";

const focusOn = (...ids: string[]) => ids.map((id) => document.getElementById(id)).find((heading) => heading)?.focus();

/** Leads to the first of these headings that is on the page. The address stays as it is. */
const JumpLink = ({ to, children }: { to: string[]; children: ReactNode }) => (
  <a href={`#${to.at(-1)}`} className="text-accent-hover underline" onClick={(event) => { event.preventDefault(); focusOn(...to); }}>{children}</a>
);

const EachMailbox = ({ id }: { id: string }) => <Link to={`/migrations/${id}/run`} className="text-accent-hover underline">See each mailbox</Link>;

const NewJobLink = ({ isMain = true }: { isMain?: boolean }) => (
  <Link to="/migrations/new" className={buttonVariants({ variant: isMain ? "default" : "outline" })}>Start a new migration</Link>
);

const Loading = () => (
  <div className="space-y-2">
    <p aria-hidden className="text-sm text-fg-muted">Loading the results</p>
    <Skeleton label="Loading the results" />
  </div>
);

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
  if (!first) return <Loading />;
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
  const navigate = useNavigate();
  const { job, mailboxes, link, look, gone, isDoubted, unread } = useRun(first);
  const isHere = useRef(false);
  useEffect(() => {
    isHere.current = true;
    return () => { isHere.current = false; };
  }, []);
  // Not from the button: the run can begin before its answer is there, and that takes the button away.
  const openRun = () => { if (isHere.current) navigate(`/migrations/${job.id}/run`); };
  const isRunning = isLive(job);
  const hasRun = job.status !== "Cancelled" || job.startedAt !== null;
  const { outcome: read, error, retry } = useOutcome(job, !isRunning && hasRun);
  // The stream tells the end of a run without its time, and without the secrets that went with it.
  const held = useMemo(() => read && withAdvice(job.finishedAt ? { ...read, job } : read), [read, job]);
  const outcome = isDoubted ? null : held;
  const isNone = outcome !== null && hasNothing(outcome);
  // The server calls a run complete that has done its work, also when it left something open.
  const isShort = outcome !== null && job.status === "Completed" && !isSafe(outcome);
  const shown: Migration = isShort ? { ...job, status: "Partial" } : job;
  const isUnknown = outcome === null && job.status === "Completed";
  const title = useRef<HTMLHeadingElement>(null);
  const keepFocus = useKeepFocus(title);
  const what = job.mode === "reconcile" ? "Check and repair" : "Copy";
  const heading = isNone ? "Nothing was copied" : isUnknown ? `${what} ended` : shown.status === "Completed" ? `${what} complete` : headingOf(shown);
  useTitle(`${isNone || isUnknown || shown.status === "Completed" ? heading : statusText(shown)}: ${nameOf(job)}`);
  useEffect(() => { title.current?.focus(); }, []);
  // While the result is in doubt it is hidden and not gone, or a half-written password would be lost at each snapshot. It keeps its height, so a reader stays at the same place.
  const hidden = { inert: isDoubted, style: isDoubted ? { visibility: "hidden" as const } : undefined };
  const place = useRef<HTMLElement | null>(null);
  useLayoutEffect(() => {
    const now = document.activeElement as HTMLElement | null;
    if (isDoubted && now?.closest("[inert]")) {
      place.current = now;
      title.current?.focus({ preventScroll: true });
    } else if (!isDoubted) {
      if (now === title.current) place.current?.focus({ preventScroll: true });
      place.current = null;
    }
  }, [isDoubted]);
  // The details have no height now, so a reader far below stands somewhere else. The browser scrolls to what gets the focus.
  const isLost = isDoubted && unread !== null;
  useEffect(() => {
    const now = document.activeElement as HTMLElement | null;
    if (!isLost || now?.matches("input, textarea")) return;
    if (now !== title.current && now !== document.body) place.current = now;
    title.current?.focus();
    title.current?.scrollIntoView({ block: "nearest" }); // it can have the focus already, and then the browser does not scroll
  }, [isLost]);

  const { from, to } = job.connections;
  const sources = useMemo(() => (mailboxes.length > 1 ? new Map(mailboxes.map(({ id, source }) => [id, source])) : null), [mailboxes]);
  const isDeleted = Boolean(job.dataDeletedAt);
  const duration = held?.results.durationSeconds;
  const [asked, setAsked] = useState(0);
  const showFailed = () => {
    setAsked(asked + 1);
    focusOn("message-log");
  };
  return (
    <div className="max-w-[1000px] space-y-8" {...keepFocus}>
      <Announcer link={link} text={outcome ? `${heading}. ${verdictOf(outcome)}` : job.dataDeletedAt ? `${heading}. ${deletedText(job.dataDeletedAt)}` : `${heading}.`} />
      <div className="space-y-4">
        <div>
          <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
            <h2 ref={title} tabIndex={-1} className="text-[length:var(--fs-h1)] font-semibold outline-none!">{heading}</h2>
            {isNone || isUnknown ? null : <StatusChip status={shown.status} mode={job.mode} cancelling={job.cancelling} />}
          </div>
          <div className="mt-1 text-sm text-fg-muted [overflow-wrap:anywhere]">
            <ProviderRoute from={job.from} to={job.to} />
            <p>
              {job.isBatch || !from || !to ? count(job.mailboxCount, "mailbox") : `${from.settings.accountEmail} to ${to.settings.accountEmail}`}
              {sources && hasRun && !isRunning ? <>{" "}<EachMailbox id={job.id} /></> : null}
            </p>
            {held && job.finishedAt ? <p {...hidden}>Ended on {timeOf(job.finishedAt)}{duration == null ? "" : `, took ${formatElapsed(duration)}`}</p> : null}
          </div>
        </div>
        <ReconnectingIndicator state={link} />
        {isRunning ? (
          <p>
            {job.status === "Paused" && !job.cancelling ? "This run is paused." : "This run is still going on."} The results are ready when it ends.{" "}
            <Link to={`/migrations/${job.id}/run`} className="text-accent-hover underline">See how far it is</Link>
          </p>
        ) : !hasRun ? (
          <div className="space-y-4">
            <p>Nothing was copied. Keep the old {job.mailboxCount > 1 ? "mailboxes" : "mailbox"}.</p>
            {job.dataDeletedAt ? (
              <>
                <p>{deletedText(job.dataDeletedAt)}</p>
                <p>Deleted: any folder names, any choice of folders, and any stored passwords and keys. No mail was deleted. Any backups of the database keep the old records until you delete those backups.</p>
              </>
            ) : null}
            <NewJobLink />
          </div>
        ) : (
          <>
            {/* The deletion is final, so the page says it before it has read the rest. */}
            {job.dataDeletedAt && !held ? <p>{deletedText(job.dataDeletedAt)}</p> : null}
            {isDoubted && unread ? <Unread error={unread} retry={look} />
              : held ? (
                <div className="relative">
                  {isDoubted ? <div className="absolute inset-x-0 top-0"><Loading /></div> : null}
                  <div {...hidden}><Verdict {...held} sources={sources} onShowFailed={showFailed} /></div>
                </div>
              )
              : error ? <Unread error={error} retry={retry} />
              : <Loading />}
          </>
        )}
      </div>

      {held ? (
        <div
          {...hidden}
          hidden={isLost} // or a reader far down has an empty screen, and the reason stands above it
          className="space-y-8 [&_button]:transition-colors" // with `visibility` in its transition a button cannot take the focus back
        >
          <Details {...held} sources={sources} onRefused={look} onStarted={openRun} onShowFailed={showFailed} />
          {isDeleted || isEmpty(held) ? null : <Downloads {...held} onAsk={look} />}
        </div>
      ) : null}
      {/* After the report, which has to be saved first, and before the log, which can be long. */}
      {isRunning || isDeleted || (hasRun && !held) ? null : (
        <div {...hidden} hidden={isLost} className="space-y-3 [&_button]:transition-colors">
          <h3 className="font-semibold print:hidden">Delete the stored records</h3>
          <DeleteData
            job={job} hasLog={held !== null && !isEmpty(held)} keptUntil={held?.results.logDeletesAt ?? null}
            warning={held && !isSafe(held) && !staysEmpty(held) ? { isByHand: isByHand(held) } : null}
            needsPass={held !== null && canPassAgain(job) && !staysEmpty(held)}
            failedBox={held && held.results.counts.failed > 0 ? failedLabel(held.results.failures.some(isToCompare)) : null}
            onAsk={look}
            onDeleted={(isNow) => { title.current?.focus(); gone(isNow); }}
          />
        </div>
      )}
      {hasRun && !isDeleted && !(held && isEmpty(held)) ? (
        <MessageLog job={job} sources={sources} missing={outcome ? missingOf(outcome.results) : 0} hasToCompare={outcome?.results.failures.some(isToCompare)} isProven={outcome !== null && isProven(outcome)} asked={asked} />
      ) : null}
    </div>
  );
}

const isUnread = ({ error }: { error: Explained | null }) => error?.code === "NOT_CHECKED";
const isSource = (error: Explained | null) => error?.code === "SOURCE_CHANGED";
const hasFolderLists = ({ includeFolders, excludeFolders }: Migration) => includeFolders.length + excludeFolders.length > 0;
/** The filters of the job fit no folder. */
const isEmpty = ({ job, results }: Outcome) => job.status === "Completed" && !job.dataDeletedAt && results.matched === null && !results.folders.length;
/** Another run would copy nothing either: no folder that fits came during the run. */
const staysEmpty = (outcome: Outcome) => isEmpty(outcome) && !outcome.mailboxes.some(({ error }) => isSource(error));
/** The first after the deletion, which leaves no folder to tell it from an empty mailbox. */
const hasNothing = (outcome: Outcome) =>
  isEmpty(outcome) || (outcome.job.dataDeletedAt !== null && outcome.job.status === "Completed" && !outcome.results.counts.total);
const isMatched = ({ job, mailboxes, results }: Outcome) =>
  results.matched === true || (job.dataDeletedAt !== null && job.status === "Completed" && results.counts.total > 0 && mailboxes.every(({ error }) => !error));
/** New mailboxes that got the mail of more than one old mailbox, with these. The check cannot always tell apart mail that two of them had. */
function sharedOf(mailboxes: MailboxProgress[]) {
  const into = new Map<string, MailboxProgress[]>();
  for (const box of mailboxes.filter(({ total }) => total)) into.set(folded(box.dest), [...(into.get(folded(box.dest)) ?? []), box]);
  return [...into.values()].filter((boxes) => boxes.length > 1);
}
const isSafe = (outcome: Outcome) => isMatched(outcome) && !sharedOf(outcome.mailboxes).length;
/** The check has found every copy that the log names. */
const isProven = ({ mailboxes, results: { matched, folders, counts } }: Outcome) =>
  matched !== null && !sharedOf(mailboxes).length && folders.reduce((sum, { destFound }) => sum + (destFound ?? 0), 0) === counts.migrated + counts.skipped;
/** A job that cannot run again shows what went wrong without the advice. */
function withAdvice(outcome: Outcome): Outcome {
  const { job, mailboxes, results } = outcome;
  if (!job.dataDeletedAt) return outcome;
  // What to do about a message that is too large needs no run.
  const failures = results.failures.map((row) => (isTooLarge(row) ? row : bare(row)));
  return { job, mailboxes: mailboxes.map(bare), results: { ...results, folders: results.folders.map(bare), failures } };
}
/** Failed messages whose copy is there or may be there: a person has to compare. */
const compareOf = ({ folders }: Pick<ResultsData, "folders">) => folders.reduce((sum, { toCompare }) => sum + toCompare, 0);
/** The other failed ones. */
const uncopiedOf = (results: ResultsData) => results.counts.failed - compareOf(results);
const sumOf = (failures: ResultsData["failures"]) => failures.reduce((sum, { count: messages }) => sum + messages, 0);
/** Each message that could not be copied is of this kind. */
const uncopiedAre = (is: typeof isTooLarge, results: ResultsData) => sumOf(results.failures.filter(is)) === uncopiedOf(results);
/** Nothing is open but what a person has to do: a new run ends the same way. */
const isByHand = (outcome: Outcome) => {
  const { mailboxes, results } = outcome;
  if (isMatched(outcome)) return !isSafe(outcome);
  return results.matched === false && !missingOf(results) && results.counts.failed > 0 && uncopiedAre(isForHand, results) && mailboxes.every(({ error }) => !error);
};
/** The last day of the mail to copy was over before the run listed any folder, so no other run finds new mail. */
const isClosed = ({ before, startedAt }: Migration) => before !== null && startedAt !== null && Date.parse(before) <= Date.parse(startedAt);
const missingOf = ({ folders }: ResultsData) => folders.reduce((sum, { destMissing }) => sum + (destMissing ?? 0), 0);

/** "a, b and c" */
const joined = (parts: string[]) => [parts.slice(0, -1).join(", "), ...parts.slice(-1)].filter(Boolean).join(" and ");

/** `at` is no date when another window has deleted and the job is not read yet. */
const deletedText = (at: string) => `The records of this migration were deleted${Date.parse(at) ? ` on ${localDay(at)}` : ""}.`;

/** Whether all mail arrived, with every fact that holds. The report says the same. What a person has to compare was copied, so it stands by itself. */
function verdictOf(outcome: Outcome): string {
  const said = factsOf(outcome);
  const toCompare = compareOf(outcome.results);
  if (!toCompare || outcome.job.dataDeletedAt) return said;
  const text = `${count(toCompare, "message")} to compare by hand.`;
  return said === NOT_COMPLETE ? `Not complete: ${text}` : `${said} ${text}`;
}

const NOT_COMPLETE = "Not complete.";

function factsOf(outcome: Outcome): string {
  const { job, mailboxes, results } = outcome;
  const { matched, folders } = results;
  const failed = uncopiedOf(results);
  if (job.dataDeletedAt) return deletedText(job.dataDeletedAt);
  if (matched) {
    return isSafe(outcome) ? "Every message that this migration covers is at the destination."
      : "The check found a copy of every message, but it cannot always tell apart mail that more than one of the old mailboxes had.";
  }
  if (isEmpty(outcome)) {
    return staysEmpty(outcome) && hasFolderLists(job) ? `No folder in the old ${mailboxes.length > 1 ? "mailboxes" : "mailbox"} fits the folders that you chose.` : "This migration covered no folder.";
  }
  if (isByHand(outcome) && failed && uncopiedAre(isTooLarge, results)) return `Not complete: ${count(failed, "message")} ${failed === 1 ? "was" : "were"} too large to copy.`;
  const refused = folders.filter(({ error }) => error).length;
  const missing = missingOf(results);
  const facts: string[] = [];
  if (refused) facts.push(`${count(refused, "folder")} could not be read at the source`);
  if (failed) facts.push(`${count(failed, "message")} could not be copied`);
  if (missing) facts.push(`${failed ? missing.toLocaleString() : count(missing, "message")} ${missing === 1 ? "is" : "are"} missing at the destination`);
  if (matched === null && !facts.length && (job.status === "Failed" || mailboxes.some(({ status }) => status === "Failed"))) {
    // One that never began is among the reasons.
    const stopped = mailboxes.filter((box) => box.startedAt && !hasEnded(box)).length;
    return `Not complete: the run stopped before its end${mailboxes.length > 1 && stopped ? ` for ${count(stopped, "mailbox")}` : ""}.`;
  }
  if (matched === null && !refused) facts.push("not every folder was compared");
  // Beside another fact it is among the reasons.
  const changed = mailboxes.filter(({ error }) => isSource(error)).length;
  if (!facts.length && changed) facts.push(`${mailboxes.length > 1 ? count(changed, "old mailbox") : "the old mailbox"} changed during the run`);
  if (facts.length) return `${matched === null && !refused && facts.length === 1 ? "Not checked" : "Not complete"}: ${joined(facts)}.`;
  return NOT_COMPLETE; // the server always has a reason
}

/**
 * In a batch: mailboxes that ended well because the folder lists fit none of their folders. Not one where such a folder
 * came during the run: another run copies it. The deletion leaves only the number of messages.
 */
function untouchedOf(outcome: Outcome): string[] {
  const { job, mailboxes, results: { folders } } = outcome;
  if (mailboxes.length < 2 || hasNothing(outcome) || (!job.dataDeletedAt && !folders.length)) return [];
  return mailboxes
    .filter(({ id, status, total, error }) => status === "Completed" && (job.dataDeletedAt ? !total : !isSource(error) && !folders.some(({ mailboxId }) => mailboxId === id)))
    .map(({ source }) => source);
}

/** Why mailboxes did not end well, one entry for each reason. What the verdict or the folder table says is left out. */
function reasonsOf({ job, mailboxes, results }: Outcome) {
  const { matched, folders } = results;
  const isSaid = ({ id, error }: MailboxProgress) =>
    (!job.dataDeletedAt && matched !== true && isSource(error)) || (error?.code === "MISSING_AT_DESTINATION" && missingOf(results) > 0)
    || folders.some((folder) => folder.mailboxId === id && folder.error?.detail === error?.detail);
  const reasons = new Map<string, { error: Explained; sources: string[]; refused: string[] }>();
  for (const box of mailboxes) {
    if (!box.error || isSaid(box)) continue;
    const reason = reasons.get(box.error.detail) ?? { error: box.error, sources: [], refused: [] };
    reason.sources.push(box.source);
    // After the end it is the one that the new mailbox did not take.
    if (box.currentFolder) reason.refused.push(pathText(box.currentFolder) + (mailboxes.length > 1 ? ` (${box.dest})` : ""));
    reasons.set(box.error.detail, reason);
  }
  return [...reasons.values()].map(({ error, sources, refused }) => ({
    sources, error: refused.length ? { ...error, diagnosis: `${error.diagnosis} ${refused.length === 1 ? "Folder in the new mailbox" : "Folders in the new mailboxes"}: ${some(refused)}.` } : error,
  }));
}

/** What the check cannot tell of such mailboxes, and what a person does about it. */
function sharedText(shared: MailboxProgress[][]) {
  const into = shared.map((boxes) => `${boxes[0]!.dest} (from ${some(boxes.map(({ source }) => source))})`);
  return `More than one old mailbox went into ${some(into)}. A message that was in more than one of them can be missing there, or be without its attachments, and this page cannot always see it. `
    + "In the old mailboxes, look for mail that was sent to more than one of these addresses, or from one of them to another. "
    + "Find each message in the new mailbox and compare the attachments. Copy by hand what is missing.";
}

/** Whose copies are missing, and what brings them back. */
function lostText(missing: number, owners: string | null) {
  const [messages, them] = missing === 1 ? ["message", "it"] : ["messages", "them"];
  const again = owners ? `The missing ${messages} ${missing === 1 ? "is" : "are"} from ${owners}. Check and repair copies ${them} again.` : `Check and repair copies the missing ${messages} again.`;
  return `${again} If somebody deleted ${them} for good in the new mailbox on purpose, do not use it: it brings ${them} back. Then this point is done. ${STAYS}`;
}

/** When a person is done with `messages` that no other run can copy. */
const followedText = (messages: number) => `When you have followed that advice${messages === 1 ? "" : " for each of them"}, this point is done. ${STAYS}`;

/** Whose messages failed, and where the reasons stand. */
function failedText(results: ResultsData, owners: string | null) {
  const failed = uncopiedOf(results);
  const areLarge = uncopiedAre(isTooLarge, results);
  const [messages, are, them] = failed === 1 ? ["message", "is", "it"] : ["messages", "are", "them"];
  const what = `${messages} that could not be copied`;
  const said = [
    owners ? `The ${what} ${are} from ${owners}.` : null,
    areLarge ? `${owners ? (failed === 1 ? "It" : "They") : `The ${what}`} ${are} too large.` : null,
  ].filter((text) => text !== null);
  if (results.failures.length) {
    const all = failed === 1 ? messages : count(failed, "message");
    said.push(`The section Why messages failed says what to do about ${said.length ? them : `the ${all} that could not be copied`}.`);
    if (uncopiedAre(isForHand, results)) said.push(followedText(failed));
  }
  return said.join(" ");
}

/** Whose messages have to be compared, and when that is done. */
function compareText(toCompare: number, owners: string | null) {
  const [messages, are, them] = toCompare === 1 ? ["message", "is", "it"] : ["messages", "are", "them"];
  return `${owners ? `The ${messages} to compare by hand ${are} from ${owners}. ` : ""}The section Messages to compare by hand says how to compare ${
    owners ? them : `the ${messages}`}. When you have compared ${them} and nothing is missing, this point is done. ${STAYS}`;
}

/** The day on which the records go: "today", "before 27 March 2027". `null` when it is over or unknown. */
function dueOf(time: string | null, now: number): string | null {
  if (!time || Date.parse(time) <= now) return null;
  return localDay(time) === localDay(new Date(now).toISOString()) ? "today" : `before ${localDay(time)}`;
}

type Sources = { sources: Map<string, string> | null };

function Verdict({ sources, onShowFailed, ...outcome }: Outcome & Sources & { onShowFailed: () => void }) {
  const { job, mailboxes, results } = outcome;
  const { matched, checkedAt, folders, logDeletesAt } = results;
  const [now] = useState(Date.now);
  const due = dueOf(logDeletesAt, now);
  const isDeleted = Boolean(job.dataDeletedAt);
  const missing = missingOf(results);
  const uncopied = uncopiedOf(results);
  const toCompare = compareOf(results);
  const compareIn = ({ id }: MailboxProgress) => compareOf({ folders: folders.filter(({ mailboxId }) => mailboxId === id) });
  const failing = sources && some(mailboxes.filter((box) => box.failed > compareIn(box)).map(({ source }) => source));
  const comparing = sources && some(mailboxes.filter(compareIn).map(({ source }) => source));
  const lossy = mailboxes.filter(({ id }) => folders.some(({ mailboxId, destMissing }) => mailboxId === id && destMissing));
  const changed = mailboxes.filter(({ error }) => isSource(error));
  // One error for each mailbox: another one can hide this one.
  const unread = mailboxes.filter((box) => isUnread(box) || (hasEnded(box) && folders.some(({ mailboxId, sourceCount, error }) => mailboxId === box.id && sourceCount === null && !error)));
  const waiting = mailboxes.filter(({ startedAt }) => !startedAt).map(({ source }) => source);
  const untouched = untouchedOf(outcome);
  const isOne = untouched.length === 1;
  const isHand = isByHand(outcome);
  const outside = outsideText(job, now);
  const mayGo = isSafe(outcome) || isHand;
  const shared = sharedOf(mailboxes);
  const hasNewMailStep = mayGo && !isClosed(job);
  const [old, its] = sources ? ["old mailboxes", "their"] : ["old mailbox", "its"];
  /** Whose it is, when there is more than one. */
  const of = (names: string[]) => (sources ? `${some(names)}: ` : "");
  const why = reasonsOf(outcome).filter((reason) => !isUnread(reason));
  const refused = folders.filter(({ error }) => error).map(({ mailboxId, source }) => pathText(source) + (sources ? ` (${sources.get(mailboxId)})` : ""));
  const [Icon, cls] = isDeleted ? [Trash2, "text-fg-muted"] as const : isSafe(outcome) ? [Check, "text-success"] as const : [AlertTriangle, "text-warning"] as const;
  // The headline has the numbers.
  const reasons: ReactNode[] = [...(isDeleted || matched ? [] : [
    refused.length ? `${refused.length === 1 ? "Folder" : "Folders"} that could not be read: ${some(refused)}. The table Folders says what to do.` : null,
    uncopied && !isHand ? failedText(results, failing) : null,
    missing ? lostText(missing, sources && some(lossy.map(({ source }) => source))) : null,
    toCompare && !isHand ? compareText(toCompare, comparing) : null,
    ...why.slice(0, 3).map(({ error, sources: names }) => of(names) + error.diagnosis),
    why.length > 3 ? `and ${count(why.length - 3, "more reason")} below` : null,
    unread.length ? `${of(unread.map(({ source }) => source))}A folder of the new mailbox could not be read, so nobody knows whether every copy is there.` : null,
    changed.length ? `${of(changed.map(({ source }) => source))}The old mailbox changed after this run had read its list of messages, for example by new mail.${
      missing ? " Check and repair copies what is new there too." : ` Choose ${againLabel(job)} to copy what is new there.`}${outside ? ` It copies only mail from before ${day(job.before!)}.` : ""}` : null,
    waiting.length ? (
      <>
        {count(waiting.length, "mailbox")} {waiting.length === 1 ? "was" : "were"} not started in this run{sources ? <>: {some(waiting)}. <EachMailbox id={job.id} /></> : "."}
      </>
    ) : null,
  ]), mayGo || !shared.length ? null : sharedText(shared)].filter(Boolean);
  const limits = (title: string) => (hasLimits(job) ? (
    <div>
      <p><strong className="font-semibold">{title}</strong></p>
      <ul className="list-disc pl-5">{scopeLines(job).map((line) => <li key={line}>{line}</li>)}</ul>
    </div>
  ) : null);
  return (
    <div className="flex items-start gap-3 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)]">
      <Icon size={20} aria-hidden data-verdict={isDeleted ? "deleted" : matched && isHand ? "by-hand" : String(matched)} className={`mt-0.5 shrink-0 ${cls}`} />
      <div className="min-w-0 space-y-2 [overflow-wrap:anywhere]">
        <p className="text-[length:var(--fs-h2)] leading-snug font-semibold">{verdictOf(outcome)}</p>
        {staysEmpty(outcome) ? limits("You chose:") : null}
        {mayGo ? null : (
          <p>
            <strong className="font-semibold">Keep the {old} for now.</strong>{" "}
            {staysEmpty(outcome) ? `To copy mail, ${hasFolderLists(job) ? "choose other folders in" : "start"} a new migration.` : (
              // First why, then what to do. Without a button to run it again, the reasons have no advice.
              <span className="print:hidden"><JumpLink to={isDeleted ? ["run-again"] : [...(refused.length ? ["folders"] : []), "what-went-wrong", "why-failed", ...(missing ? [] : ["to-compare"]), "run-again"]}>See what to do next</JumpLink></span>
            )}
          </p>
        )}
        {staysEmpty(outcome) ? <NewJobLink /> : null}
        {isDeleted ? (
          <>
            <p>Deleted: the message log, the folder names and numbers, and any stored passwords and keys. No mail was deleted.</p>
            <p>The mailbox addresses, the numbers below and the other settings stay. This page can no longer tell whether the mailboxes match, and it can no longer name single messages.</p>
            <p>Any backups of the database keep the old records until you delete those backups.</p>
          </>
        ) : null}
        {reasons.length ? <ul className="list-disc space-y-1 pl-5">{reasons.map((text, i) => <li key={i}>{text}</li>)}</ul> : null}
        {untouched.length ? (
          <div className="flex items-start gap-2">
            <AlertTriangle size={16} aria-hidden className="mt-1 shrink-0 text-warning" />
            <p className="min-w-0">
              <strong className="font-semibold">Nothing was copied from {isOne ? `${untouched[0]}.` : count(untouched.length, "mailbox")}</strong>
              {isOne ? "" : `: ${some(untouched)}.`}
              {isDeleted ? " This page can no longer tell why." : ` This migration covers none of ${isOne ? "its" : "their"} folders.`}
              {/* Else the box says it for all of them. */}
              {mayGo ? ` Keep ${isOne ? "this mailbox" : "these mailboxes"} for now.` : ""}
              {isDeleted ? "" : ` To copy ${isOne ? "its" : "their"} mail, choose other folders in a new migration.`}
            </p>
          </div>
        ) : null}
        {staysEmpty(outcome) ? null : limits("Only a part of the mail is covered:")}
        {mayGo || staysEmpty(outcome) || !hasLimits(job) ? null : <p>This page says nothing about the rest.</p>}
        {mayGo ? (
          <div>
            <p>{isHand ? <strong className="font-semibold">Keep the {old} until you have done these steps:</strong> : `Before you delete the ${old}:`}</p>
            {/* What a person can only press is not on paper. */}
            <ol className="list-decimal space-y-1 pl-5">
              {isHand && uncopied && !uncopiedAre(isTooLarge, results) ? (
                <li>
                  The section <JumpLink to={["why-failed"]}>Why messages failed</JumpLink> says what to do about the {uncopied === 1 ? "message" : count(uncopied, "message")} that could not be copied.
                  {failing ? ` ${uncopied === 1 ? "It is" : "They are"} from ${failing}.` : ""} {followedText(uncopied)}
                </li>
              ) : isHand && uncopied ? (
                <li>
                  Save the {uncopied === 1 ? "message that was" : "messages that were"} too large to copy.
                  {failing ? ` ${uncopied === 1 ? "It is" : "They are"} from ${failing}.` : ""}
                  <span className="print:hidden">{" "}<button type="button" onClick={onShowFailed} className="text-accent-hover underline">See which {uncopied === 1 ? "one" : "ones"}</button>.</span>{" "}
                  When you have saved {uncopied === 1 ? "it or left it" : "them or left them"} out, this point is done. {STAYS}
                </li>
              ) : null}
              {isHand && toCompare ? (
                <li>
                  Compare {toCompare === 1 ? "the message" : `the ${count(toCompare, "message")}`} by hand.{comparing ? ` ${toCompare === 1 ? "It is" : "They are"} from ${comparing}.` : ""}{" "}
                  <span className="print:hidden"><JumpLink to={["to-compare"]}>How to compare {toCompare === 1 ? "it" : "them"}</JumpLink>.{" "}</span>If nothing is missing, this point is done. {STAYS}
                </li>
              ) : null}
              {shared.length ? <li>{sharedText(shared)} Then this point is done. {STAYS}</li> : null}
              {hasLimits(job) ? <li>Look at the rest of {its} mail in your mail program, and save what you need. This page says nothing about that mail.</li> : null}
              {/* The deletion takes the folder lists, and leaves the dates. */}
              {isDeleted ? <li>If this migration was {hasLimits(job) ? "also " : ""}set to copy only some folders, look at the other folders of the {old} and save what you need. This page can no longer say which folders were left out.</li> : null}
              {/* Else new mail goes on to a mailbox that is about to go. */}
              <li>
                If new mail for your domain still goes to the {old}, switch the domain first. Keep the {old} for at least 72 hours after the switch.
                {canPassAgain(job) ? <span className="print:hidden"> The steps are under <JumpLink to={[SWITCH]}>{switchTitle(job)}</JumpLink>.</span> : null}
              </li>
              {hasNewMailStep ? (
                <li className={isDeleted ? undefined : "print:hidden"}>
                  {isDeleted ? `If new mail has arrived in the ${old} since the last run, start a new migration for it.`
                    : outside ? `If the ${old} ${sources ? "have" : "has"} mail from ${day(job.before!)} on, start a new migration for it. This one copies only mail from before that day.`
                    : `If new mail has arrived in the ${old} since this run, choose ${againLabel(job)}.`}
                </li>
              ) : null}
              <li>Save the contacts, calendars and mail rules of the {old}. Only mail was copied.</li>
              {isDeleted ? null : <li className="print:hidden"><JumpLink to={["download"]}>Download the report</JumpLink>{shared.length ? "" : " as your proof"}{due ? `, ${due}` : ""}.</li>}
            </ol>
          </div>
        ) : null}
        {!checkedAt || isDeleted ? null : matched !== null ? (
          <p className="text-sm text-fg-muted">
            Checked on {timeOf(checkedAt)}.
            {/* The list says it already, but not on paper. */}
            <span className={hasNewMailStep ? "hidden print:inline" : undefined}> Mail that reached the {old} later is not in this result.</span>
          </p>
        ) : folders.some(({ sourceCount, error }) => sourceCount !== null && !error) ? (
          <p className="text-sm text-fg-muted">The folders that show a number &quot;in source&quot; were compared on {timeOf(checkedAt)} or later.</p>
        ) : null}
      </div>
    </div>
  );
}

function Details({ sources, onRefused, onStarted, onShowFailed, ...outcome }: Outcome & Sources & Pick<RunAgainProps, "onRefused" | "onStarted"> & { onShowFailed: () => void }) {
  const { job, mailboxes, results } = outcome;
  const { counts, folders, failures, notes } = results;
  const [now] = useState(Date.now);
  const isDone = mailboxes.every(hasEnded);
  const repairs = repaired(job);
  const missing = missingOf(results);
  const toCompare = compareOf(results);
  const askAi = useAskAi(job.id, results.aiHelp, onRefused);
  // The deletion takes the folders, and with them how many of these a person has to compare.
  const isMixed = job.dataDeletedAt !== null && job.mode === "reconcile" && counts.failed > 0;
  const numbers: [string, number][] = [["Copied", counts.migrated], ["Already there", counts.skipped], [isMixed ? "Failed or to compare" : "Failed", uncopiedOf(results)],
    ...(toCompare ? [["To compare by hand", toCompare] as [string, number]] : []), ...(isDone ? [["Total", counts.total] as [string, number]] : [])];
  return (
    <>
      <section className="space-y-3">
        <h3 className="font-semibold">Messages</h3>
        <dl className="grid grid-cols-2 gap-3 sm:grid-cols-[repeat(auto-fit,minmax(8rem,1fr))]">
          {numbers.map(([label, value]) => (
            <div key={label} className="rounded-[var(--radius)] border border-border bg-surface px-3 py-2.5 max-sm:odd:last:col-span-2">
              <dt className="text-xs text-fg-muted">{label}</dt>
              <dd className="mono text-[length:var(--fs-h2)] font-semibold">{value.toLocaleString()}</dd>
            </div>
          ))}
        </dl>
        {repairs ? <p className="text-sm">{repairs}</p> : null}
        {/* The server does not say which run it was, so the second sentence also stands after a first one. */}
        {isDone ? null : <p className="text-sm">This run did not finish, so these numbers may not include every message. They can also include messages of an earlier run that this run did not look at.</p>}
        {isDone && folders.some(({ error }) => error) ? <p className="text-sm">These numbers can also include messages of an earlier run that this run did not look at.</p> : null}
        {missing ? <p className="text-sm">Copied and Already there also count the {count(missing, "message")} that {missing === 1 ? "is" : "are"} missing at the destination now.</p> : null}
      </section>
      <MailboxErrors {...outcome} askAi={askAi} />
      <FolderTable folders={folders} sources={sources} hasNewMail={mailboxes.some(({ error }) => isSource(error))} hasDates={Boolean(job.since || job.before)} askAi={askAi} />
      {job.dataDeletedAt ? null : <FailureList failures={failures} total={isDone ? counts.failed : null} askAi={askAi} onShow={onShowFailed} />}
      {job.dataDeletedAt ? null : <NoteList notes={notes} />}
      {staysEmpty(outcome) ? null : (
        <Again job={job} mailboxes={mailboxes} isRepair={missing > 0} needsRun={!isSafe(outcome) && !isByHand(outcome)} lead={leadOf(outcome, now)} purpose={purposeOf(outcome, now)} onRefused={onRefused} onStarted={onStarted} />
      )}
    </>
  );
}

/** Before the button for the run that is recommended. An advice that is more than a new run comes first, or the run fails again. */
function leadOf(outcome: Outcome, now: number): string {
  const { job } = outcome;
  const first = reasonsOf(outcome).map(({ error }) => error).filter(({ suggestion }) => suggestion && !/^(Run|Try again|Use Check and repair|If |Nothing to do)/.test(suggestion));
  if (first.length) {
    // The button asks for these.
    if (first.every((error) => refusedSides(error, job).length)) {
      return `Use ${againLabel(job)} and enter the right ${joined([...new Set(first.map(({ code }) => SECRETS[REFUSED_BY[code]!] ?? "password"))])}.`;
    }
    return `First do what stands under What went wrong. Then use ${againLabel(job)}.`;
  }
  return canPassAgain(job) && !outsideText(job, now) ? "Recommended now, and again in step 6." : "Recommended now.";
}

/** What a new run is for now. */
function purposeOf(outcome: Outcome, now: number): string {
  const { job, mailboxes, results: { matched } } = outcome;
  const outside = outsideText(job, now);
  const hasSteps = canPassAgain(job); // a note above them names the mail that is outside
  const say = (text: string) => (outside && !hasSteps ? `${text} ${outside}` : text);
  const it = hasSteps ? "A second pass" : "Run again";
  const last = outside ? `from before ${day(job.before!)}` : "";
  const news = last ? `what is new ${last}` : "new mail";
  if (matched === null) return say(`${it} copies the mail ${last ? `${last} ` : ""}that was not copied yet and tries failed messages once more.`);
  if (isClosed(job) && matched) return say("There is nothing more to copy now.");
  if (isClosed(job) && !mailboxes.some(({ error }) => isSource(error))) return say(`${it} tries failed messages once more.`);
  if (isByHand(outcome) && uncopiedAre(isTooLarge, outcome.results)) return say(`${it} copies ${news}.`); // their entry says when another run helps
  return say(`${it} copies ${news} and tries failed messages once more.`);
}

/**
 * `isRepair`: copies are missing, and only a check and repair brings them back. `needsRun`: a new run can bring mail that is not known to be there.
 * `lead` and `purpose`: of a new run.
 */
function Again({ job, mailboxes, isRepair, needsRun, lead, purpose, onRefused, onStarted }: { isRepair: boolean; needsRun: boolean; lead: string; purpose: string } & Pick<RunAgainProps, "job" | "mailboxes" | "onRefused" | "onStarted">) {
  /** From an answer to one of the buttons, so that the other does not ask for a secret that the server has taken. */
  const [answered, setAnswered] = useState<Migration | null>(null);
  const now = answered ?? job;
  if (job.dataDeletedAt) {
    return (
      <NextStep heading={needsRun ? "Check again" : "Copy more mail"}>
        <p className="text-sm">
          The records of this migration were deleted, so it cannot run again.{" "}
          {needsRun ? "Start a new migration for the same mailboxes. Mail that is already there is found and not copied twice." : "To copy new mail, start a new migration."}
        </p>
        <NewJobLink isMain={needsRun} />
      </NextStep>
    );
  }
  const both = { job: now, mailboxes, onAnswer: setAnswered, onRefused, onStarted };
  const goesOn = job.mode === "reconcile" && job.status !== "Completed"; // the rule of the server
  const hasSteps = canPassAgain(job);
  const choices = [
    hasSteps ? <SecondPass key="rerun" {...both} isMain={!isRepair && needsRun} lead={lead} purpose={purpose} /> : <Choice
      key="rerun" {...both} action="rerun" label="Run again" isMain={!isRepair && needsRun} lead={lead}
      text={`${purpose}${goesOn ? " It goes on with the check and repair." : ""}`}
    />,
    <Choice
      key="reconcile" {...both} action="reconcile" label="Check and repair" isMain={isRepair} lead="Recommended, unless somebody deleted this mail on purpose."
      text="Use Check and repair when copied mail is not in the new mailbox any more. It compares both mailboxes and copies what is missing."
    >
      <div className="text-sm">
        <Disclosure label="If you used another tool before">
          <p>Mail that another tool copied also gets its missing attachments. If that tool put mail into a different folder, the mail is copied again.</p>
        </Disclosure>
      </div>
    </Choice>,
  ];
  return <NextStep heading={hasSteps ? "What to do next" : "Run it again"}><div className={`grid gap-6 ${hasSteps ? "" : "md:grid-cols-2"}`}>{isRepair ? choices.reverse() : choices}</div></NextStep>;
}

const NextStep = ({ heading, children }: { heading: string; children: ReactNode }) => (
  <section className="space-y-4 print:hidden">
    <h3 id="run-again" tabIndex={-1} className="font-semibold outline-none!">{heading}</h3>
    {children}
  </section>
);

function Choice({ lead, text, children, ...button }: { lead: string; text: string; children?: ReactNode } & Omit<RunAgainProps, "describedBy">) {
  const id = useId();
  return (
    <div className="space-y-3">
      <p id={id} className="text-sm">{button.isMain ? `${lead} ` : ""}{text}</p>
      <RunAgain {...button} describedBy={id} />
      {children}
    </div>
  );
}

/** What a person can change after a refused sign-in: the button for a new run has a field for the secret. */
function SignInHelp({ error, job }: { error: Explained; job: Migration }) {
  if (job.dataDeletedAt || !refusedSides(error, job).length) return null;
  const secret = SECRETS[REFUSED_BY[error.code]!];
  return (
    <p>
      {secret ? `You can enter the ${secret} again with ${againLabel(job)}. To change anything else of the connection`
        : `You can enter a new password with ${againLabel(job)}. To change the username or the region`},{" "}
      <Link to="/migrations/new" className="text-accent-hover underline">start a new migration</Link>.
    </p>
  );
}

function MailboxErrors({ askAi, ...outcome }: Outcome & { askAi: AskAi | null }) {
  const reasons = reasonsOf(outcome);
  if (!reasons.length) return null;
  return (
    <section className="space-y-3">
      <h3 id="what-went-wrong" tabIndex={-1} className="font-semibold outline-none!">What went wrong</h3>
      <ul className="space-y-3">
        {reasons.map(({ error, sources }) => (
          <li key={error.detail} className="space-y-1">
            {outcome.mailboxes.length > 1 ? <p className="text-sm font-medium [overflow-wrap:anywhere]">{some(sources)}</p> : null}
            <ExplainedAlert error={error} isQuiet advice={<SignInHelp error={error} job={outcome.job} />}>
              <AskLocalAi ask={askAi} error={error} />
            </ExplainedAlert>
          </li>
        ))}
      </ul>
    </section>
  );
}

/** `onAsk`: the browser keeps the refusal of a download to itself, so the page asks too, and goes to sign-in when the session has ended. */
function Downloads({ onAsk, ...outcome }: Outcome & { onAsk: () => void }) {
  const { job, results: { matched, logDeletesAt } } = outcome;
  const [now] = useState(Date.now);
  const due = dueOf(logDeletesAt, now);
  const isDone = isSafe(outcome) || isByHand(outcome);
  const isProof = isDone && !sharedOf(outcome.mailboxes).length;
  return (
    <section className="space-y-2 print:hidden">
      <h3 id="download" tabIndex={-1} className="font-semibold outline-none!">Download the report</h3>
      <p>
        {isProof ? "Your proof of what was copied: the numbers of each folder on both sides. The report does not list single messages."
          : `The report has ${isDone ? "" : "the result of this run and "}the numbers of each folder ${matched === null ? "that was compared" : "on both sides"}. It does not list single messages.`}
        {isDone ? "" : " After the next run, download a new report."}
      </p>
      {/* The server can come to it some time after that day. */}
      {due ? <p>Download it {due}.{due === "today" ? " The message log and the folder numbers are deleted here today." : ""}</p> : null}
      <p className="flex flex-wrap gap-x-5 gap-y-1">
        {([["pdf", "Report to print (PDF)"], ["csv", "Report as a table (CSV)"]] as const).map(([format, text]) => (
          // `download`: a refusal does not take the place of the page. The server gives the name of the file.
          <a key={format} href={reportUrl(job.id, format)} download onClick={onAsk} onAuxClick={({ button }) => { if (button === 1) onAsk(); }} className="inline-flex min-h-6 items-center gap-1.5 text-accent-hover underline">
            <Download size={14} aria-hidden /> {text}
          </a>
        ))}
      </p>
    </section>
  );
}
