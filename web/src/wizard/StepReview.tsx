import { type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";
import { Link, Navigate } from "react-router-dom";
import { CheckCircle2, Loader2, TriangleAlert } from "lucide-react";
import { ApiError } from "../api/client";
import { approve, getMailboxes, getMigration, getPreflight, startPreflight } from "../api/migrations";
import type { Explained, IssueType, MailboxProgress, Migration, PreflightIssue, PreflightPlan, RemediationAction } from "../api/types";
import { ErrorAlert, ExplainedAlert, HelpLink } from "../components/ErrorAlert";
import { Field, Form, SelectField } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Button } from "../components/ui/button";
import { sideOf } from "../lib/passwords";
import { useAction } from "../lib/useAction";
import { count, formatBytes, formatDuration, some } from "./format";
import { Address } from "./MailboxTable";
import { stepFor } from "./ResumeStep";
import { ScopeLines } from "./ScopeLines";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

const ACTION: Record<RemediationAction, string> = {
  None: "Leave it as it is", RetryWithBackoff: "Try again", FlattenFolder: "Join deeper levels into one name",
  SanitizeFolderName: "Clean the name", RenameFolder: "Rename", MergeFolder: "Put the mail into one folder",
  SkipMessage: "Leave these messages out",
};
const FIX: Partial<Record<IssueType, Partial<Record<RemediationAction, string>>>> = {
  IllegalFolderName: { SanitizeFolderName: "Replace what is not allowed with _" },
  ReservedFolderName: { SanitizeFolderName: "Add _ to the name", MergeFolder: "Use the destination's own folder" },
  FolderPathTooLong: { SanitizeFolderName: "Shorten the name" },
  FolderCollision: { MergeFolder: "Merge both folders into one" },
};
/** An entry of the lists is written as it was typed. */
const nameOf = ({ path, issueType }: PreflightIssue) =>
  issueType === "SharedDestination" ? "Several mailboxes, one destination"
  : issueType === "HiddenFolders" ? "Folders that are not copied"
  : path.join(issueType === "ScopeNotFound" ? "/" : " › ") || "The whole mailbox";

/** They are about the whole list, and their text names its mailboxes. */
const isOfAll = ({ issueType }: PreflightIssue) => issueType === "ScopeNotFound" || issueType === "SharedDestination";

interface Answer { action: RemediationAction; newName: string }

const firstAnswer = ({ options, recommendedAction }: PreflightIssue): Answer => ({
  action: options.includes(recommendedAction) ? recommendedAction : options[0], newName: "",
});

const isChanged = (issue: PreflightIssue, { action }: Answer) => action !== firstAnswer(issue).action;

const isStuck = ({ severity, options }: PreflightIssue) => severity === "Blocker" && options.length === 0;

/** The field for it. */
const newNameOf = (id: string) => `name-${id}`;

const isUnnamed = ({ action, newName }: Answer) => action === "RenameFolder" && !newName.trim();

/** What keeps the start closed. */
function missingIn(issues: PreflightIssue[], answerTo: (issue: PreflightIssue) => Answer, titleOf: (issue: PreflightIssue) => string) {
  const stuck = issues.filter(isStuck).length;
  if (stuck) return { text: `${stuck} must be solved before you can start`, names: [] };
  const names = issues.filter((issue) => isUnnamed(answerTo(issue))).map(titleOf);
  return names.length ? { text: `${names.length} ${names.length === 1 ? "needs" : "need"} a new name before you can start`, names } : null;
}

export function StepReview() {
  const { migration, setMigration } = useWizard();
  const { id, status } = migration;
  // A draft is scanned when the step is opened, but not again by itself after a scan that failed.
  const [isDue, setIsDue] = useState(status === "Draft" && !migration.error);
  const [plan, setPlan] = useState<PreflightPlan | null>(null);
  /** Of a batch: the source address of each mailbox, by its id. */
  const [sources, setSources] = useState<ReadonlyMap<string, string>>(new Map());
  const [answers, setAnswers] = useState<Record<string, Answer>>({});
  const [isRecommended, setIsRecommended] = useState(false);
  const { run, busy, error } = useAction();
  const [lost, setLost] = useState<ApiError | null>(null);
  const title = useRef<HTMLHeadingElement>(null);

  const readJob = useCallback(() => run(() => getMigration(id), setMigration), [run, id, setMigration]);
  const scan = useCallback(
    () => run(async () => {
      await startPreflight(id);
      return getMigration(id).catch((failure: ApiError) => {
        setLost(failure); // the scan runs, so this is no failure of it
        return null;
      });
    }, (job) => {
      setIsDue(false);
      if (job) setMigration(job);
    }),
    [run, id, setMigration],
  );

  const isHere = status === "Draft" ? migration.mode === "migrate" : stepFor(migration) === "review";
  useEffect(() => { if (isDue && isHere) void scan(); }, [isDue, isHere, scan]);
  useEffect(() => {
    if (migration.status !== "AwaitingApproval") return;
    void run(async () => {
      const next = await getPreflight(id);
      return { next, all: migration.isBatch && next.issues.length ? await getMailboxes(id) : [] };
    }, ({ next, all }) => {
      if (next.scanning) return setMigration({ ...migration, status: "PreFlight" });
      setSources(new Map(all.map((box) => [box.id, box.source])));
      setPlan(next);
      setAnswers({});
      setIsRecommended(false);
    });
  }, [migration, run, id, setMigration]);
  // Each answer is a new job and each lost one a new error, so this looks again until the scan has ended.
  useEffect(() => {
    if ((migration.status !== "PreFlight" && !lost) || lost?.status === 404) return;
    let active = true;
    const timer = setTimeout(() => {
      getMigration(id).then((job) => {
        if (!active) return;
        setLost(null);
        setMigration(job);
      }, (failure: ApiError) => { if (active) setLost(failure); });
    }, 1500);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [migration, lost, id, setMigration]);

  if (!isHere) return <Navigate to={`/migrations/${id}/${stepFor(migration)}`} replace />;

  const again = (text: string, what: () => Promise<void>, variant: "default" | "outline" = "outline") => (
    <Button
      type="button" variant={variant}
      onClick={() => {
        title.current?.focus(); // this button goes away
        setPlan(null);
        void what();
      }}
    >
      {text}
    </Button>
  );

  const shown = status === "AwaitingApproval" ? plan : null;
  const answerTo = (issue: PreflightIssue) => answers[issue.id] ?? firstAnswer(issue);
  const titleOf = (issue: PreflightIssue) => {
    const source = isOfAll(issue) ? undefined : sources.get(issue.mailboxId);
    return nameOf(issue) + (source ? ` in ${source}` : "");
  };
  const missing = shown && missingIn(shown.issues, answerTo, titleOf);
  const isIdle = status === "Draft" && !isDue && !busy && !lost;
  const isScanning = !error && !shown && !isIdle && lost?.status !== 404;

  return (
    <div className="space-y-5">
      <h2 ref={title} tabIndex={-1} className="text-[length:var(--fs-h1)] font-semibold">Review the plan</h2>
      {/* One element that stays. A screen reader reads what changes in it. */}
      <p role="status" className={isScanning ? "text-fg-muted" : "sr-only"}>
        {isScanning ? (
          <>
            <Loader2 size={16} aria-hidden className="mr-2.5 inline animate-spin" />
            Reading the folders of your {migration.mailboxCount > 1 ? count(migration.mailboxCount, "mailbox") : "mailbox"}. This can take some minutes. Nothing is copied yet.
          </>
        ) : shown ? `The scan has ended. ${shown.issues.length ? count(shown.issues.length, "note") : "No issues found"}.${missing ? ` ${missing.text}.` : ""}` : null}
      </p>
      {lost ? (
        <ErrorAlert {...errorAlertProps(lost)} message={lost.status === 404 ? lost.message : `${lost.message} This page goes on asking.`}>
          {wayOut(lost, migration)}
        </ErrorAlert>
      ) : null}
      {error ? (
        <ErrorAlert {...errorAlertProps(error)}>
          <p>{wayOut(error, migration)}</p>
          {status === "Draft" ? again("Scan again", scan) : again("Try again", readJob)}
        </ErrorAlert>
      ) : shown ? (
        <>
          <Plan
            plan={shown}
            sources={sources}
            titleOf={titleOf}
            answerTo={answerTo}
            missing={missing}
            setAnswer={(issue, answer) => {
              setAnswers((all) => ({ ...all, [issue]: answer }));
              setIsRecommended(false);
            }}
            isRecommended={isRecommended}
            recommend={() => {
              // A name that was typed for the recommended choice stays.
              setAnswers(Object.fromEntries(shown.issues.flatMap((issue) => (isChanged(issue, answerTo(issue)) ? [] : [[issue.id, answerTo(issue)]]))));
              setIsRecommended(true);
            }}
            onChanged={() => void readJob()}
          />
          {again("Scan again", scan)}
        </>
      ) : isIdle ? (
        migration.error && migration.isBatch ? (
          <Unopened id={id} error={migration.error} connections={migration.connections} scanAgain={(variant) => again("Scan again", scan, variant)} />
        ) : migration.error ? (
          <ExplainedAlert error={ofScan(migration.error)}>
            <Connections id={id} />
            {again("Scan again", scan)}
          </ExplainedAlert>
        ) : (
          <ErrorAlert message="The settings were changed during the scan, so there is no plan.">{again("Scan again", scan)}</ErrorAlert>
        )
      ) : null}
    </div>
  );
}

const Connections = ({ id }: { id: string }) => (
  <p className="flex flex-wrap gap-x-4">
    {(["from", "to"] as const).map((side) => (
      <Link key={side} to={`/migrations/${id}/connect/${side}`} className="py-0.5 text-accent-hover underline">
        Check the {side === "from" ? "source" : "destination"} connection
      </Link>
    ))}
  </p>
);

const MOST_LINES = 50;

/** The mail server is away or over a limit. The same scan can work later. */
const isPassing = ({ code }: Explained) => /_(UNAVAILABLE|UNREACHABLE|TEMPORARY_FAULT|THROTTLED|LIMIT_REACHED|DAILY_LIMIT)$/.test(code);

const LATER = "Wait a few minutes, then press Scan again.";
const NOT_FOUND = "Check the address. When it is right, create the mailbox first, then press Scan again.";
const ADVICE: Partial<Record<string, string>> = {
  IMAP_UNAVAILABLE: `${LATER} If it fails again, check the host name, the port and the firewall.`,
  GRAPH_TEMPORARY_FAULT: `${LATER} If it fails again, look at the service status page of Microsoft 365.`,
  GMAIL_TEMPORARY_FAULT: `${LATER} If it fails again, look at the service status page of Google Workspace.`,
  IMAP_LIMIT_REACHED: "Ask the mail provider which limit applies, then press Scan again.",
  GMAIL_DAILY_LIMIT: "Press Scan again when the limit has ended.",
  SERVER_UNREACHABLE: `${LATER} If it fails again, check the network and the server.`,
  // A scan takes a folder that has gone for an empty one, so this is the mailbox.
  GRAPH_NOT_FOUND: NOT_FOUND,
  GMAIL_NOT_FOUND: NOT_FOUND,
};

/** The server's advice is for a run, which tries again by itself and has seen each mailbox. A scan that has ended does not. */
const ofScan = (error: Explained): Explained => ({
  ...error,
  suggestion: ADVICE[error.code] ?? (isPassing(error) ? LATER
    // The button of this page.
    : error.suggestion.replace(/\b(run (it |the migration )?again|test again)\b/gi, (words) => (words.startsWith("R") ? "Press Scan again" : "press Scan again"))),
});

function reasonOf(error: Explained) {
  const { diagnosis, suggestion } = ofScan(error);
  return `${diagnosis} ${suggestion}`.trim();
}

/** Of a longer list nobody has to scroll to the buttons below it. */
const SHORT_LIST = 5;

/** Why a batch has no plan. The scan goes on after a mailbox that it could not open, so there can be more than the one that the job names. */
function Unopened({ id, error, connections: { from, to }, scanAgain }: {
  id: string; error: Explained; connections: Migration["connections"]; scanAgain: (variant: "default" | "outline") => ReactNode;
}) {
  const { run, error: unread } = useAction();
  const [all, setAll] = useState<MailboxProgress[] | null>(null);
  const title = useId();
  useEffect(() => { void run(() => getMailboxes(id), setAll); }, [run, id]);
  if (!all && !unread) return <Skeleton label="Loading the mailboxes" />;
  const failed = (all ?? []).flatMap((box) => (box.error ? [{ ...box, error: box.error }] : []));
  const errors = failed.length ? failed.map((box) => box.error) : [error];
  const isLater = errors.every(isPassing);
  // Every pair goes into the one account of an IMAP destination, so the list of mailboxes has nothing to correct.
  const imapSide = to?.provider === "imap" && from?.provider !== "imap" ? "to" : "from";
  const isOfDest = errors.every((one) => one.detail.startsWith("imap:") && (sideOf(one) ?? imapSide) === "to");
  const correct = (
    <Button key="correct" asChild variant={isLater ? "outline" : "default"} className="h-auto min-h-9 text-center whitespace-normal">
      {isOfDest ? <Link to={`/migrations/${id}/connect/to`}>Correct the destination connection</Link>
        : <Link to={`/migrations/${id}/scope`}>Correct the mailboxes or their passwords</Link>}
    </Button>
  );
  const buttons = <div className="flex flex-wrap gap-3 py-1">{isLater ? [scanAgain("default"), correct] : [correct, scanAgain("outline")]}</div>;
  if (!failed.length) return <ExplainedAlert error={ofScan(error)}>{buttons}<Connections id={id} /></ExplainedAlert>;
  const isLong = failed.length > SHORT_LIST;
  const isShared = failed.every((box) => reasonOf(box.error) === reasonOf(failed[0].error));
  return (
    <ErrorAlert
      message={<strong id={title} className="font-semibold">{failed.length.toLocaleString()} of {count(all!.length, "mailbox")} could not be scanned</strong>}
      technicalDetail={`${error.code} ${error.detail}`}
    >
      {isShared ? <p>{reasonOf(failed[0].error)}</p> : null}
      {isLong ? buttons : null}
      <ul aria-labelledby={title} className="list-disc space-y-1 pl-5 [overflow-wrap:anywhere]">
        {failed.slice(0, MOST_LINES).map((box) => (
          <li key={box.id}><span className="font-medium"><Address>{box.source}</Address> to <Address>{box.dest}</Address></span>{isShared ? null : `: ${reasonOf(box.error)}`}</li>
        ))}
      </ul>
      {failed.length > MOST_LINES ? <p>and {(failed.length - MOST_LINES).toLocaleString()} more</p> : null}
      {isLong ? null : buttons}
      {error.helpUrl ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
      <Connections id={id} />
    </ErrorAlert>
  );
}

/** More notes with a choice than this are closed, each mailbox for itself. */
const MOST_OPEN = 7;

/** The notes of one mailbox in a long plan. `isDue`: something in it keeps the start closed. */
function Closed({ summary, isDue, children }: { summary: ReactNode; isDue: boolean; children: ReactNode }) {
  // It stays open when the first letter of a new name is typed.
  const [isOpen, setIsOpen] = useState(false);
  return (
    <details open={isOpen || isDue} onToggle={(event) => setIsOpen(event.currentTarget.open)} className="rounded-[var(--radius)] border border-border px-3 py-1.5">
      <summary className="min-h-6 cursor-pointer text-sm [overflow-wrap:anywhere]">{summary}</summary>
      <div className="my-1.5">{children}</div>
    </details>
  );
}

function Plan({ plan: { scanNo, issues, estimate }, sources, titleOf, answerTo, missing, setAnswer, isRecommended, recommend, onChanged }: {
  plan: PreflightPlan;
  sources: ReadonlyMap<string, string>;
  titleOf: (issue: PreflightIssue) => string;
  answerTo: (issue: PreflightIssue) => Answer;
  missing: ReturnType<typeof missingIn>;
  setAnswer: (issue: string, answer: Answer) => void;
  isRecommended: boolean;
  /** Takes the recommended choice for every note. */
  recommend: () => void;
  /** The server has a newer plan. */
  onChanged: () => void;
}) {
  const { migration, setMigration } = useWizard();
  const { isBatch, connections: { from, to } } = migration;
  const open = issues.filter((issue) => issue.options.length > 0);
  const isEmpty = estimate.folderCount === 0;
  const listId = useId();
  // In a batch many mailboxes can have a folder "Outbox". What is about the whole list stands first.
  const groups = new Map<string, PreflightIssue[]>([["", []]]);
  for (const issue of issues) {
    const source = (isOfAll(issue) ? "" : sources.get(issue.mailboxId)) ?? "";
    const notes = groups.get(source);
    if (notes) notes.push(issue);
    else groups.set(source, [issue]);
  }
  const isLong = open.length > MOST_OPEN;
  const warned = issues.filter(isOfAll).length;
  const changed = open.filter((issue) => isChanged(issue, answerTo(issue))).length;
  const [each, change] = issues.length === 1 ? ["It", "it"] : ["Each choice", "an answer"];

  /** What to look at first, and that the rest is answered. */
  function todo() {
    const left = open.length - changed;
    const now = changed ? `${count(changed, "answer")} changed${left ? `, the ${left === 1 ? "other is the recommended one" : "others are the recommended ones"}` : ""}.` : "";
    if (!warned && changed) return `${now} You can start now.`;
    if (!warned) return open.length ? `${each} already has the recommended answer, so you can start now or change ${change}.` : null;
    if (warned === issues.length) return warned === 1 ? "Check it first." : "Check them first.";
    const first = `Check the ${warned === 1 ? "note" : count(warned, "note")} with a warning sign first.`;
    if (!open.length) return first;
    if (changed) return `${first} ${now}`;
    const rest = open.length < issues.length - warned ? `The ${open.length === 1 ? "one" : open.length.toLocaleString()} with a choice` : `The other ${open.length === 1 ? "one" : open.length.toLocaleString()}`;
    return `${first} ${rest} already ${open.length === 1 ? "has" : "have"} the recommended answer.`;
  }

  /** ": 2 notes, 1 answer changed" */
  function summaryOf(notes: PreflightIssue[]) {
    const answered = notes.filter((issue) => issue.options.length);
    const changed = answered.filter((issue) => isChanged(issue, answerTo(issue))).length;
    const state = changed ? `, ${count(changed, "answer")} changed` : answered.length ? `, recommended ${answered.length === 1 ? "answer" : "answers"} chosen` : "";
    return `: ${count(notes.length, "note")}${state}`;
  }

  async function start() {
    const resolutions = open.map((issue) => {
      const { action, newName } = answerTo(issue);
      return { issueId: issue.id, action, ...(action === "RenameFolder" ? { newName: newName.trim() } : {}) };
    });
    try {
      return await approve(migration.id, { scanNo, resolutions });
    } catch (refused) {
      if (!(refused instanceof ApiError)) throw refused;
      if (refused.code === "PLAN_CHANGED") onChanged();
      // The server names a refusal after the note. That of a new name belongs to its field, and goes with it.
      const isRename = (id: string) => resolutions.some(({ issueId, action }) => issueId === id && action === "RenameFolder");
      const fields = Object.entries(refused.fields).map(([id, texts]) => [isRename(id) ? newNameOf(id) : id, texts]);
      throw new ApiError(refused.status, refused.message, { ...refused, fields: Object.fromEntries(fields) });
    }
  }

  const card = (issue: PreflightIssue) => {
    const about = `${titleOf(issue)}. ${issue.description}`; // two notes can be about one folder
    const answer = answerTo(issue);
    const isRename = answer.action === "RenameFolder";
    const isAboutList = isOfAll(issue);
    return (
      <li key={issue.id} className={`space-y-3 rounded-[var(--radius)] border p-3 text-sm ${isStuck(issue) ? "border-error bg-error-bg" : "border-border"}`}>
        <div className="space-y-1 [overflow-wrap:anywhere]">
          {isStuck(issue) ? (
            <p className="flex items-center gap-1.5 font-medium"><TriangleAlert size={14} aria-hidden className="text-error" />Must be solved first</p>
          ) : null}
          <p className="flex items-start gap-1.5 text-left font-medium">
            {isAboutList ? <TriangleAlert size={14} aria-hidden className="mt-1 shrink-0 text-warning" /> : null}
            <span dir="auto">{nameOf(issue)}</span>
          </p>
          <p>{issue.description}</p>
          {isAboutList ? (
            <Link to={`/migrations/${migration.id}/scope`} className="inline-block py-0.5 text-accent-hover underline">
              {issue.issueType === "SharedDestination" ? "Correct the list" : "Change the folder lists"}
            </Link>
          ) : null}
        </div>
        {issue.options.length ? (
          <SelectField
            name={issue.id} label="What to do" aria-label={`What to do with ${about}`} value={answer.action}
            options={issue.options.map((option) => [option, FIX[issue.issueType]?.[option] ?? ACTION[option]])}
            onChange={(e) => setAnswer(issue.id, { ...answer, action: e.target.value as RemediationAction })}
          />
        ) : null}
        {isRename ? (
          <Field
            name={newNameOf(issue.id)} label="New name" aria-label={`New name for ${about}`} dir="auto" autoComplete="off"
            value={answer.newName} onChange={(e) => setAnswer(issue.id, { ...answer, newName: e.target.value })}
          />
        ) : null}
      </li>
    );
  };

  return (
    <Form
      submit="Start migration" waiting="Starting…" isStart button={{ className: "w-auto", disabled: isEmpty || missing !== null }}
      work={start} done={setMigration} wayOut={(refused) => wayOut(refused, migration)}
    >
      <div className="space-y-1 rounded-[var(--radius)] border border-border bg-surface p-3 text-sm [overflow-wrap:anywhere]">
        {!isBatch && from && to ? <p className="font-medium">From {from.settings.accountEmail} to {to.settings.accountEmail}</p> : null}
        <ScopeLines {...migration} />
        <ul className="flex flex-wrap gap-x-5 gap-y-1">
          <li>{count(estimate.mailboxCount, "mailbox")}</li>
          <li>{count(estimate.folderCount, "folder")}</li>
          <li>{count(estimate.messageCount, "message")}</li>
          <li>{formatBytes(estimate.totalBytes)}</li>
          <li>Takes {formatDuration(estimate.estimatedDurationSeconds)}</li>
        </ul>
      </div>
      {isEmpty ? (
        <p className="text-sm">
          <span>No folder is left to copy. Check the folder lists.</span>{" "}
          <Link to={`/migrations/${migration.id}/scope`} className="text-accent-hover underline">Go to the folder lists</Link>
        </p>
      ) : issues.length === 0 ? (
        <p className="flex items-start gap-2 text-sm">
          <CheckCircle2 size={16} aria-hidden className="mt-0.5 shrink-0 text-success" /> No problem found. Everything is ready to start.
        </p>
      ) : (
        <p className="text-sm [overflow-wrap:anywhere]">
          {count(issues.length, "note")} from the scan.{" "}
          {missing ? `${missing.text}${missing.names.length ? `: ${some(missing.names)}` : ""}.`
            : todo()}
        </p>
      )}
      {/* It stays after its press, or the focus would go with it. */}
      {open.length > 1 && (isRecommended || changed > 0) ? (
        <div className="flex flex-wrap items-center gap-3">
          <Button type="button" variant="outline" onClick={recommend}>Use the recommended choice for all</Button>
          <p role="status" className="text-sm text-fg-muted">{isRecommended ? "Every note has the recommended choice." : null}</p>
        </div>
      ) : null}
      <div className={isLong ? "space-y-1.5" : "space-y-4"}>
        {[...groups].map(([source, notes], i) => {
          if (!notes.length) return null;
          const list = <ul aria-labelledby={source ? `${listId}-${i}` : undefined} className="space-y-3">{notes.map(card)}</ul>;
          if (!source) return <div key={source}>{list}</div>;
          const head = <h3 id={`${listId}-${i}`} className={isLong ? "inline font-semibold" : "pt-2 font-semibold [overflow-wrap:anywhere]"}><Address>{source}</Address></h3>;
          if (!isLong) return <div key={source} className="space-y-4">{head}{list}</div>;
          return (
            <Closed key={source} isDue={notes.some((issue) => isStuck(issue) || isUnnamed(answerTo(issue)))} summary={<>{head}{summaryOf(notes)}</>}>
              {list}
            </Closed>
          );
        })}
      </div>
      {issues.some(isStuck) ? <p className="text-xs text-fg-muted">Solve the problems marked “Must be solved first”, then scan again.</p> : null}
    </Form>
  );
}
