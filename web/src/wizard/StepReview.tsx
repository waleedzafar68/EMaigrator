import { useCallback, useEffect, useRef, useState } from "react";
import { Link, Navigate } from "react-router-dom";
import { CheckCircle2, Loader2, TriangleAlert } from "lucide-react";
import { ApiError } from "../api/client";
import { approve, getMigration, getPreflight, startPreflight } from "../api/migrations";
import type { IssueType, PreflightIssue, PreflightPlan, RemediationAction } from "../api/types";
import { ErrorAlert, ExplainedAlert } from "../components/ErrorAlert";
import { Field, Form, SelectField } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { count, day, formatBytes, formatDuration } from "./format";
import { stepFor } from "./ResumeStep";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

const ACTION: Record<RemediationAction, string> = {
  None: "Leave it as it is", RetryWithBackoff: "Try again", FlattenFolder: "Join the deeper levels into one folder name",
  SanitizeFolderName: "Clean the name", RenameFolder: "Rename", MergeFolder: "Put the mail into one folder",
  SkipMessage: "Leave these messages out",
};
const FIX: Partial<Record<IssueType, Partial<Record<RemediationAction, string>>>> = {
  IllegalFolderName: { SanitizeFolderName: "Replace what is not allowed with _" },
  ReservedFolderName: {
    SanitizeFolderName: "Add _ to the name", MergeFolder: "Put the mail into the folder of that name at the destination",
  },
  FolderPathTooLong: { SanitizeFolderName: "Shorten the name" },
  FolderCollision: { MergeFolder: "Put the mail of both folders into one" },
};
const nameOf = ({ path }: PreflightIssue) => path.join(" › ") || "The whole mailbox";

interface Answer { action: RemediationAction; newName: string }

const firstAnswer = ({ options, recommendedAction }: PreflightIssue): Answer => ({
  action: options.includes(recommendedAction) ? recommendedAction : options[0], newName: "",
});

export function StepReview() {
  const { migration, setMigration } = useWizard();
  const { id, status } = migration;
  // A draft is scanned when the step is opened, but not again by itself after a scan that failed.
  const [isDue, setIsDue] = useState(status === "Draft" && !migration.error);
  const [plan, setPlan] = useState<PreflightPlan | null>(null);
  const [answers, setAnswers] = useState<Record<string, Answer>>({});
  const { run, busy, error } = useAction();
  const [lost, setLost] = useState<ApiError | null>(null);
  const title = useRef<HTMLHeadingElement>(null);

  const readJob = useCallback(() => run(() => getMigration(id), setMigration), [run, id, setMigration]);
  const scan = useCallback(
    () => run(() => startPreflight(id).then(() => getMigration(id)), (job) => {
      setIsDue(false);
      setMigration(job);
    }),
    [run, id, setMigration],
  );

  const isHere = status === "Draft" ? migration.mode === "migrate" : stepFor(migration) === "review";
  useEffect(() => { if (isDue && isHere) void scan(); }, [isDue, isHere, scan]);
  useEffect(() => {
    if (migration.status !== "AwaitingApproval") return;
    void run(() => getPreflight(id), (next) => {
      if (next.scanning) return setMigration({ ...migration, status: "PreFlight" });
      setPlan(next);
      setAnswers({});
    });
  }, [migration, run, id, setMigration]);
  // Each answer is a new job and each lost one a new error, so this looks again until the scan has ended.
  useEffect(() => {
    if (migration.status !== "PreFlight" || lost?.status === 404) return;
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

  const again = (text: string, what: () => Promise<void>) => (
    <Button
      type="button" variant="outline"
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
  const isIdle = status === "Draft" && !isDue && !busy;
  const isScanning = !error && !shown && !isIdle;

  return (
    <div className="space-y-5">
      <h2 ref={title} tabIndex={-1} className="text-[length:var(--fs-h1)] font-semibold">Review the plan</h2>
      {/* One element that stays. A screen reader reads what changes in it. */}
      <p role="status" className={isScanning ? "text-fg-muted" : "sr-only"}>
        {isScanning ? (
          <>
            <Loader2 size={16} aria-hidden className="mr-2.5 inline animate-spin" />
            Reading the folders of your mailbox. This can take some minutes. Nothing is copied yet.
          </>
        ) : shown ? `The scan has ended. ${shown.issues.length ? count(shown.issues.length, "note") : "No issues found"}.` : null}
      </p>
      {isScanning && lost ? (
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
            answers={answers}
            setAnswer={(issue, answer) => setAnswers((all) => ({ ...all, [issue]: answer }))}
            onChanged={() => void readJob()}
          />
          {again("Scan again", scan)}
        </>
      ) : isIdle ? (
        migration.error ? (
          <ExplainedAlert error={migration.error}>
            <p className="flex flex-wrap gap-x-4">
              {(["from", "to"] as const).map((side) => (
                <Link key={side} to={`/migrations/${id}/connect/${side}`} className="py-0.5 text-accent-hover underline">
                  Check the {side === "from" ? "source" : "destination"} connection
                </Link>
              ))}
            </p>
            {again("Scan again", scan)}
          </ExplainedAlert>
        ) : (
          <ErrorAlert message="The settings were changed during the scan, so there is no plan.">{again("Scan again", scan)}</ErrorAlert>
        )
      ) : null}
    </div>
  );
}

function Plan({ plan: { scanNo, issues, estimate }, answers, setAnswer, onChanged }: {
  plan: PreflightPlan;
  answers: Record<string, Answer>;
  setAnswer: (issue: string, answer: Answer) => void;
  /** The server has a newer plan. */
  onChanged: () => void;
}) {
  const { migration, setMigration } = useWizard();
  const { isBatch, connections: { from, to }, since, before, includeFolders, excludeFolders } = migration;
  const answerTo = (issue: PreflightIssue) => answers[issue.id] ?? firstAnswer(issue);
  const open = issues.filter((issue) => issue.options.length > 0);
  const isStuck = (issue: PreflightIssue) => issue.severity === "Blocker" && issue.options.length === 0;
  const isUnnamed = (issue: PreflightIssue) => {
    const { action, newName } = answerTo(issue);
    return action === "RenameFolder" && !newName.trim();
  };
  const isEmpty = estimate.folderCount === 0;
  const unnamed = open.filter(isUnnamed).map(nameOf);
  const blocked = issues.some(isStuck) ? "Solve the problems marked “Must be solved first”, then scan again."
    : unnamed.length ? `Type a new name for: ${unnamed.join(", ")}.`
    : null;
  const [each, change] = issues.length === 1 ? ["It", "it"] : [open.length === issues.length ? "Each" : "Each choice", "an answer"];

  async function start() {
    const resolutions = open.map((issue) => {
      const { action, newName } = answerTo(issue);
      return { issueId: issue.id, action, ...(action === "RenameFolder" ? { newName: newName.trim() } : {}) };
    });
    try {
      return await approve(migration.id, { scanNo, resolutions });
    } catch (refused) {
      if (refused instanceof ApiError && refused.code === "PLAN_CHANGED") onChanged();
      throw refused;
    }
  }

  return (
    <Form
      submit="Start migration" waiting="Starting…" isStart button={{ className: "w-auto", disabled: isEmpty || blocked !== null }}
      work={start} done={setMigration} wayOut={(refused) => wayOut(refused, migration)}
    >
      <div className="space-y-1 rounded-[var(--radius)] border border-border bg-surface p-3 text-sm [overflow-wrap:anywhere]">
        {!isBatch && from && to ? <p className="font-medium">From {from.settings.accountEmail} to {to.settings.accountEmail}</p> : null}
        {since ? <p>Only mail since {day(since)}</p> : null}
        {before ? <p>Only mail before {day(before)}</p> : null}
        {includeFolders.length ? <p>Only the folders in your list</p> : null}
        {excludeFolders.length ? <p>Without the folders in your list</p> : null}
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
        <p className="text-sm">
          {count(issues.length, "note")} from the scan.{" "}
          {!open.length ? null
            : blocked ? `${each} already has the usual answer. You can change it.`
            : `${each} already has the usual answer, so you can start now or change ${change}.`}
        </p>
      )}
      <ul className="space-y-3">
        {issues.map((issue) => {
          const path = nameOf(issue);
          const about = `${path}. ${issue.description}`; // two notes can be about one folder
          const answer = answerTo(issue);
          const isRename = answer.action === "RenameFolder";
          return (
            <li key={issue.id} className={`space-y-3 rounded-[var(--radius)] border p-3 text-sm ${isStuck(issue) ? "border-error bg-error-bg" : "border-border"}`}>
              <div className="space-y-1 [overflow-wrap:anywhere]">
                {isStuck(issue) ? (
                  <p className="flex items-center gap-1.5 font-medium"><TriangleAlert size={14} aria-hidden className="text-error" />Must be solved first</p>
                ) : null}
                <p dir="auto" className="text-left font-medium">{path}</p>
                <p>{issue.description}</p>
              </div>
              {issue.options.length ? (
                <SelectField
                  // The server names a refusal after the note. That of a new name belongs to the field below.
                  name={isRename ? "" : issue.id} label="What to do" aria-label={`What to do with ${about}`} value={answer.action}
                  options={issue.options.map((option) => [option, FIX[issue.issueType]?.[option] ?? ACTION[option]])}
                  onChange={(e) => setAnswer(issue.id, { ...answer, action: e.target.value as RemediationAction })}
                />
              ) : null}
              {isRename ? (
                <Field
                  name={issue.id} label="New name" aria-label={`New name for ${about}`} dir="auto" autoComplete="off"
                  value={answer.newName} onChange={(e) => setAnswer(issue.id, { ...answer, newName: e.target.value })}
                />
              ) : null}
            </li>
          );
        })}
      </ul>
      {blocked ? <p className="text-xs text-fg-muted">{blocked}</p> : null}
    </Form>
  );
}
