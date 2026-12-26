import { useCallback, useEffect, useRef, useState } from "react";
import { Link, Navigate } from "react-router-dom";
import { CheckCircle2, Loader2, TriangleAlert } from "lucide-react";
import { ApiError } from "../api/client";
import { approve, getMigration, getPreflight, startPreflight } from "../api/migrations";
import type { PreflightIssue, PreflightPlan, RemediationAction } from "../api/types";
import { ErrorAlert, ExplainedAlert } from "../components/ErrorAlert";
import { Field, Form, SelectField } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { count, formatBytes, formatDuration } from "./format";
import { stepFor } from "./ResumeStep";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

const ACTION: Record<RemediationAction, string> = {
  None: "Leave it as it is", RetryWithBackoff: "Try again", FlattenFolder: "Join the deeper levels into one folder name",
  SanitizeFolderName: "Clean the name", RenameFolder: "Rename", MergeFolder: "Put the mail into one folder",
  SkipMessage: "Leave these messages out",
};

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
  // Each answer of the server is a new job, so this looks again until the scan has ended.
  useEffect(() => {
    if (migration.status === "AwaitingApproval") {
      void run(() => getPreflight(id), (next) => {
        if (next.scanning) return setMigration({ ...migration, status: "PreFlight" });
        setPlan(next);
        setAnswers({});
      });
    }
    if (migration.status !== "PreFlight") return;
    const timer = setTimeout(() => void readJob(), 1500);
    return () => clearTimeout(timer);
  }, [migration, run, id, readJob, setMigration]);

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

  return (
    <div className="space-y-5">
      <h2 ref={title} tabIndex={-1} className="text-[length:var(--fs-h1)] font-semibold">Review the plan</h2>
      {error ? (
        <ErrorAlert {...errorAlertProps(error)}>
          <p>{wayOut(error, migration)}</p>
          {status === "Draft" ? again("Scan again", scan) : again("Try again", readJob)}
        </ErrorAlert>
      ) : status === "AwaitingApproval" && plan ? (
        <>
          <Plan
            plan={plan}
            answers={answers}
            setAnswer={(issue, answer) => setAnswers((all) => ({ ...all, [issue]: answer }))}
            onChanged={() => void readJob()}
          />
          {again("Scan again", scan)}
        </>
      ) : status === "Draft" && !isDue && !busy ? (
        migration.error ? (
          <ExplainedAlert error={migration.error}>{again("Scan again", scan)}</ExplainedAlert>
        ) : (
          <ErrorAlert message="The settings were changed during the scan, so there is no plan.">{again("Scan again", scan)}</ErrorAlert>
        )
      ) : (
        <p role="status" className="flex items-start gap-2.5 text-fg-muted">
          <Loader2 size={16} aria-hidden className="mt-1 shrink-0 animate-spin" />
          Reading the folders of your mailbox. This can take some minutes. Nothing is copied yet.
        </p>
      )}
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
  const answerTo = (issue: PreflightIssue) => answers[issue.id] ?? firstAnswer(issue);
  const open = issues.filter((issue) => issue.options.length > 0);
  const isStuck = (issue: PreflightIssue) => issue.severity === "Blocker" && issue.options.length === 0;
  const isUnnamed = (issue: PreflightIssue) => {
    const { action, newName } = answerTo(issue);
    return action === "RenameFolder" && !newName.trim();
  };
  const isEmpty = estimate.folderCount === 0;
  const blocked = issues.some(isStuck) ? "Solve the problems marked “Must be solved first”, then scan again."
    : open.some(isUnnamed) ? "Type a new name for each folder that you rename."
    : null;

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
      <ul className="flex flex-wrap gap-x-5 gap-y-1 rounded-[var(--radius)] border border-border bg-surface p-3 text-sm">
        <li>{count(estimate.mailboxCount, "mailbox")}</li>
        <li>{count(estimate.folderCount, "folder")}</li>
        <li>{count(estimate.messageCount, "message")}</li>
        <li>{formatBytes(estimate.totalBytes)}</li>
        <li>Takes {formatDuration(estimate.estimatedDurationSeconds)}</li>
      </ul>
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
          {open.length ? "Each choice below already has the usual answer. Change it where you want something else." : null}
        </p>
      )}
      <ul className="space-y-3">
        {issues.map((issue) => {
          const path = issue.path.join("/") || "The whole mailbox";
          const answer = answerTo(issue);
          return (
            <li key={issue.id} className={`space-y-3 rounded-[var(--radius)] border p-3 text-sm ${isStuck(issue) ? "border-error bg-error-bg" : "border-border"}`}>
              <div className="space-y-1 [overflow-wrap:anywhere]">
                {isStuck(issue) ? (
                  <p className="flex items-center gap-1.5 font-medium"><TriangleAlert size={14} aria-hidden className="text-error" />Must be solved first</p>
                ) : null}
                <p dir="auto" className="font-medium">{path}</p>
                <p>{issue.description}</p>
              </div>
              {issue.options.length ? (
                <SelectField
                  name={issue.id} label="What to do" aria-label={`What to do with ${path}`} value={answer.action}
                  options={issue.options.map((option) => [option, ACTION[option]])}
                  onChange={(e) => setAnswer(issue.id, { ...answer, action: e.target.value as RemediationAction })}
                />
              ) : null}
              {answer.action === "RenameFolder" ? (
                <Field
                  name={`${issue.id} name`} label="New name" aria-label={`New name for ${path}`} dir="auto" autoComplete="off"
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
