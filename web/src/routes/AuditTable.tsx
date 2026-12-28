import { AlertTriangle, Check, Circle, type LucideIcon, MinusCircle, X } from "lucide-react";
import { memo, useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { getAudit } from "../api/migrations";
import type { AuditEntry, Migration, PageOf } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import { useAction } from "../lib/useAction";
import { count, localDay } from "../wizard/format";
import { isLive } from "../wizard/ResumeStep";
import { isToCompare } from "./FailureList";
import { newPath, PathName } from "./FolderTable";

/** What became of a message. "Copied" can be the work of an earlier run, and says nothing about where the message is now. */
function fateOf({ status, error }: AuditEntry, isRunning: boolean, isProven: boolean): [text: string, Icon: LucideIcon, cls: string] {
  switch (status) {
    // A tick only for what the check has found.
    case "Migrated": return isProven ? ["At the destination", Check, "text-success"] : ["Copied", Circle, "text-fg-muted"];
    case "Skipped": return error ? [error.diagnosis, MinusCircle, "text-fg-muted"] : ["Already there", ...(isProven ? [Check, "text-success"] as const : [Circle, "text-fg-muted"] as const)];
    case "Failed": return isToCompare({ error }) ? ["To compare by hand", AlertTriangle, "text-warning"] : ["Failed", X, "text-error"];
    case "Pending": return [isRunning ? "Not copied yet" : "Not reached", Circle, "text-fg-muted"];
    case "Writing": return [isRunning ? "Copying" : "Not reached", Circle, "text-fg-muted"];
    default: return [status, Circle, "text-fg-muted"]; // of a server that is newer than this page
  }
}

export interface AuditTableProps {
  entries: AuditEntry[];
  isRunning?: boolean;
  /** The job keeps the subjects. Without them the Message-ID says which one it is. */
  hasSubjects?: boolean;
  /** The address of each mailbox, when there is more than one. */
  sources?: Map<string, string> | null;
  /** The last check has found every copy, so a row may say that its message is there. */
  isProven?: boolean;
}

/** `memo`: thousands of rows, and a search field beside them. */
export const AuditTable = memo(function AuditTable({ entries, isRunning = false, hasSubjects = true, sources = null, isProven = false }: AuditTableProps) {
  return (
    <div role="region" aria-label="Message log" tabIndex={0} className="overflow-x-auto rounded-[var(--radius)] border border-border bg-surface-raised">
      <table className="w-full text-left text-sm">
        <thead>
          <tr className="border-b border-border text-xs text-fg-muted max-sm:sr-only [&>*]:px-3 [&>*]:py-2 [&>*]:font-medium">
            <th scope="col">{hasSubjects ? "Subject" : "Message-ID"}</th>
            <th scope="col">Result</th>
            <th scope="col">Folder</th>
            <th scope="col">Date</th>
          </tr>
        </thead>
        <tbody>
          {entries.map((entry) => {
            const { id, mailboxId, subject, messageId, date, sourceFolder, destFolder, status, error } = entry;
            const [text, Icon, cls] = fateOf(entry, isRunning, isProven);
            const path = status === "Migrated" ? newPath(sourceFolder, destFolder) : null;
            return (
              <tr key={id} tabIndex={-1} className="border-b border-border align-top last:border-0 max-sm:block max-sm:py-2 [&>*]:px-3 max-sm:[&>*]:block max-sm:[&>*]:py-0.5 sm:[&>*]:py-2">
                <th scope="row" className="font-medium sm:min-w-40 lg:min-w-64 [overflow-wrap:anywhere]">
                  {/* The server forgets the subjects before the rest of the log. */}
                  {subject ? <span dir="auto">{subject}</span> : <span className="mono">{messageId ?? "No Message-ID"}</span>}
                  {/* The advice says to look for it. */}
                  {subject && messageId && isToCompare({ error }) ? <span className="mono block text-xs font-normal"> {messageId}</span> : null}
                </th>
                <td className="sm:min-w-40">
                  <span className={`flex items-start gap-1.5 ${cls}`}><Icon size={14} aria-hidden className="mt-[3px] shrink-0" />{text}</span>
                  {error && status !== "Skipped" ? <p>{error.diagnosis}</p> : null}
                </td>
                <td className="sm:min-w-32 [overflow-wrap:anywhere]">
                  <PathName path={sourceFolder} />
                  {path ? <span className="block text-xs text-fg-muted">copied to <PathName path={path} /></span> : null}
                  {sources ? <span className="block text-xs text-fg-muted">{sources.get(mailboxId)}</span> : null}
                </td>
                <td className="whitespace-nowrap text-fg-muted">{date ? localDay(date) : "No date"}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
});

export interface MessageLogProps {
  job: Migration;
  sources: Map<string, string> | null;
  /** Copied messages that the last check did not find. */
  missing: number;
  /** Among the failed ones are messages that a person has to compare. */
  hasToCompare?: boolean;
  isProven?: boolean;
  /** Counts how often the page asked for the failed messages. */
  asked?: number;
  /** When the records of this job are deleted by themselves. */
  keptUntil?: string | null;
}

/** Every message of a job. It is read again from its start when a run begins or ends, because rows can appear behind a page that was read. */
export function MessageLog({ job, sources, missing, hasToCompare = false, isProven = false, asked = 0, keptUntil = null }: MessageLogProps) {
  const { id, finishedAt, storeSubjects } = job;
  const [now] = useState(Date.now);
  const isRunning = isLive(job);
  const [text, setText] = useState("");
  const [failuresOnly, setFailuresOnly] = useState(false);
  const [answered, setAnswered] = useState(asked);
  if (asked !== answered) {
    setAnswered(asked);
    setFailuresOnly(true);
    setText("");
  }
  const [attempt, setAttempt] = useState(0);
  // The page shows folder levels as "A › B", and the server knows them as "A/B". A name or subject with " › " in itself is not found.
  const q = text.trim().replaceAll(" › ", "/");
  const wish = `${failuresOnly} ${q}`;
  const [read, setRead] = useState<{ wish: string; page: PageOf<AuditEntry> } | null>(null);
  const [failed, setFailed] = useState<{ wish: string; error: unknown } | null>(null);
  const { run: runMore, busy: isLoading, error: moreError, forget } = useAction();
  /** Of the list that is shown. It ends with a new search, and when a run begins or ends. */
  const signal = useRef<AbortSignal | null>(null);
  // Kept while a search finds nothing, which is when these two are needed.
  const [seen, setSeen] = useState({ copied: false, noSubject: false });
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const stop = new AbortController();
    signal.current = stop.signal;
    forget();
    // A search without a hit reads every row, so it waits until the person has typed it, and the one before is dropped.
    const timer = setTimeout(() => {
      getAudit(id, { q, failuresOnly }, stop.signal).then(
        (page) => {
          if (stop.signal.aborted) return;
          setRead({ wish, page });
          setFailed(null);
        },
        (error: unknown) => { if (!stop.signal.aborted) setFailed({ wish, error }); },
      );
    }, q ? 300 : 0);
    return () => {
      clearTimeout(timer);
      stop.abort();
    };
  }, [id, q, failuresOnly, wish, isRunning, finishedAt, attempt, forget]);

  const { items = [], nextAfter = null } = read?.page ?? {};
  const error = failed?.wish === wish ? failed.error : null;
  const isOld = read?.wish !== wish;
  const copied = seen.copied || items.some(({ status }) => status === "Migrated");
  const noSubject = seen.noSubject || items.some(({ subject }) => !subject);
  if (copied !== seen.copied || noSubject !== seen.noSubject) setSeen({ copied, noSubject });

  function loadMore() {
    const mine = signal.current!;
    const work = () => getAudit(id, { q, failuresOnly, after: nextAfter! }, mine).catch((failure: unknown) => {
      if (mine.aborted) return null;
      throw failure;
    });
    void runMore(work, (next) => {
      if (!next || mine.aborted) return;
      flushSync(() => setRead((last) => last && { wish, page: { ...next, items: [...last.page.items, ...next.items] } }));
      list.current?.querySelectorAll<HTMLElement>("tbody tr")[items.length]?.focus(); // the button is far below now, or gone
    });
  }

  const hasRest = !isRunning && items.some(({ status, error }) => status === "Pending" || status === "Writing" || (status === "Skipped" && error));
  const nothing = q ? `No ${failuresOnly ? "failed " : ""}message fits this search.`
    : failuresOnly ? "No message failed."
    : isRunning ? "No message is in the log yet."
    : "No message is in the log.";
  const says = error || (isOld && !read) ? "" : isOld ? "Searching…" : items.length ? `${nextAfter ? "The first " : ""}${count(items.length, "message")}.${
    hasRest ? " This also counts messages that this run did not reach, or that are no longer in the old mailbox." : ""}` : nothing;

  return (
    <section className="space-y-3">
      <div>
        <h3 id="message-log" tabIndex={-1} className="font-semibold outline-none!">Message log</h3>
        <p className="text-sm text-fg-muted">
          Every message and what became of it.
          {storeSubjects ? "" : " This migration does not store subjects, so the log shows the Message-ID of each message."}
          {isRunning ? " Messages that are copied from now on appear here when the run ends." : ""}
          {missing ? ` ${missing.toLocaleString()} of the copied messages ${missing === 1 ? "is" : "are"} not at the destination any more. The log cannot tell which. The table Folders shows in which ${missing === 1 ? "folder it is" : "folders they are"} missing.` : ""}
        </p>
        {isRunning || isProven || missing || !copied ? null : (
          <p className="text-sm text-fg-muted">Copied: by this run or an earlier one. It does not say that the message is still there.</p>
        )}
        {/* The server can come to it some time after that day. */}
        {keptUntil && Date.parse(keptUntil) > now ? (
          <p className="text-sm text-fg-muted">Message records are kept in your own database, readable for anyone who can open it, until {localDay(keptUntil)}.</p>
        ) : null}
      </div>
      {/* On paper they say that the log below is not whole. */}
      <div className={`flex flex-wrap items-end gap-x-4 gap-y-2 ${q || failuresOnly ? "" : "print:hidden"}`}>
        <div className="w-full space-y-1.5 sm:w-80">
          <label htmlFor="log-search" className="text-sm font-medium">Search by {storeSubjects ? "subject, " : ""}folder or Message-ID</label>
          <Input ref={search} id="log-search" type="search" autoComplete="off" spellCheck={false} maxLength={500} value={text} onChange={(event) => setText(event.target.value)} />
        </div>
        <label className="flex min-h-9 items-center gap-2 text-sm">
          <input type="checkbox" checked={failuresOnly} onChange={(event) => setFailuresOnly(event.target.checked)} className="size-4 accent-accent-hover" />
          Only failed messages{hasToCompare ? " and messages to compare" : ""}
        </label>
      </div>
      {storeSubjects && noSubject ? (
        <p className="text-sm text-fg-muted print:hidden">Subjects are deleted before the rest of the log. A search by subject finds only messages that still have one.</p>
      ) : null}
      <p role="status" className="text-sm text-fg-muted empty:hidden">{says}</p>
      {error ? (
        <ErrorAlert {...errorAlertProps(error)}>
          <Button
            type="button" variant="outline" size="sm"
            onClick={() => {
              search.current?.focus(); // this button goes
              setFailed(null);
              setAttempt((n) => n + 1);
            }}
          >
            Try again
          </Button>
        </ErrorAlert>
      ) : !read ? <Skeleton label="Loading the message log" /> : items.length ? (
        <div ref={list} aria-busy={isOld} className={isOld ? "opacity-60" : undefined}>
          <AuditTable entries={items} isRunning={isRunning} hasSubjects={storeSubjects} sources={sources} isProven={isProven} />
        </div>
      ) : null}
      {moreError ? <ErrorAlert {...errorAlertProps(moreError)} /> : null}
      {nextAfter && !isOld && !error ? (
        <Button type="button" variant="outline" size="sm" className="print:hidden" aria-disabled={isLoading} onClick={loadMore}>{isLoading ? "Loading…" : "Load more"}</Button>
      ) : null}
    </section>
  );
}
