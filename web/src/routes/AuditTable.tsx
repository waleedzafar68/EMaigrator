import { Check, Circle, type LucideIcon, MinusCircle, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { getAudit } from "../api/migrations";
import type { AuditEntry, Migration, PageOf } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Button } from "../components/ui/button";
import { Input } from "../components/ui/input";
import { useAction } from "../lib/useAction";
import { count, day } from "../wizard/format";
import { isLive } from "../wizard/ResumeStep";
import { newName, pathText } from "./FolderTable";

/** What became of a message. An earlier run may have copied it, so the text is about where it is, not about who brought it. */
function fateOf({ status, error }: AuditEntry, isRunning: boolean, isMissing: boolean): [text: string, Icon: LucideIcon, cls: string] {
  switch (status) {
    case "Migrated": return [isMissing ? "Copied" : "At the destination", Check, "text-success"];
    case "Skipped": return error ? [error.diagnosis, MinusCircle, "text-fg-muted"] : ["Already there", Check, "text-success"];
    case "Failed": return ["Failed", X, "text-error"];
    case "Pending": return [isRunning ? "Not copied yet" : "Not reached", Circle, "text-fg-muted"];
    case "Writing": return [isRunning ? "Copying" : "Not reached", Circle, "text-fg-muted"];
    default: return [status, Circle, "text-fg-muted"]; // of a server that is newer than this page
  }
}

export interface AuditTableProps {
  entries: AuditEntry[];
  isRunning?: boolean;
  /** The job keeps the subjects. Without them the message ID says which one it is. */
  hasSubjects?: boolean;
  /** The address of each mailbox, when there is more than one. */
  sources?: Map<string, string> | null;
  /** Some copied messages are not at the destination any more. Nobody knows which, so no row may say that it is there. */
  isMissing?: boolean;
}

export function AuditTable({ entries, isRunning = false, hasSubjects = true, sources = null, isMissing = false }: AuditTableProps) {
  return (
    <div role="region" aria-label="Message log" tabIndex={0} className="overflow-x-auto rounded-[var(--radius)] border border-border bg-surface-raised">
      <table className="w-full text-left text-sm">
        <thead>
          <tr className="border-b border-border text-xs text-fg-muted max-sm:sr-only [&>*]:px-3 [&>*]:py-2 [&>*]:font-medium">
            <th scope="col">{hasSubjects ? "Subject" : "Message ID"}</th>
            <th scope="col">Result</th>
            <th scope="col">Folder</th>
            <th scope="col">Date</th>
          </tr>
        </thead>
        <tbody>
          {entries.map((entry) => {
            const { id, mailboxId, subject, messageId, date, sourceFolder, destFolder, status, error } = entry;
            const [text, Icon, cls] = fateOf(entry, isRunning, isMissing);
            const name = status === "Migrated" ? newName(sourceFolder, destFolder) : null;
            return (
              <tr key={id} tabIndex={-1} className="border-b border-border align-top last:border-0 max-sm:block max-sm:py-2 [&>*]:px-3 max-sm:[&>*]:block max-sm:[&>*]:py-0.5 sm:[&>*]:py-2">
                <th scope="row" className="font-medium sm:min-w-40 [overflow-wrap:anywhere]">
                  {/* The server forgets the subjects before the rest of the log. */}
                  {subject ? <span dir="auto">{subject}</span> : <span className="mono">{messageId ?? "No message ID"}</span>}
                </th>
                <td className="sm:min-w-40">
                  <span className={`flex items-start gap-1.5 ${cls}`}><Icon size={14} aria-hidden className="mt-[3px] shrink-0" />{text}</span>
                  {error && status !== "Skipped" ? <p>{error.diagnosis}</p> : null}
                </td>
                <td className="sm:min-w-32 [overflow-wrap:anywhere]">
                  <span dir="auto">{pathText(sourceFolder)}</span>
                  {name ? <span className="block text-xs text-fg-muted">copied to <span dir="auto">{name}</span></span> : null}
                  {sources ? <span className="block text-xs text-fg-muted">{sources.get(mailboxId)}</span> : null}
                </td>
                <td className="whitespace-nowrap text-fg-muted">{date ? day(date) : "No date"}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** Every message of a job. It is read again from its start when a run begins or ends, because rows can appear behind a page that was read. */
export function MessageLog({ job, sources, missing }: { job: Migration; sources: Map<string, string> | null; missing: number }) {
  const { id, finishedAt, storeSubjects } = job;
  const isRunning = isLive(job);
  const [text, setText] = useState("");
  const [failuresOnly, setFailuresOnly] = useState(false);
  const [attempt, setAttempt] = useState(0);
  // The page shows folder levels as "A › B", and the server knows them as "A/B".
  const q = text.trim().replaceAll(" › ", "/");
  const wish = `${failuresOnly} ${q}`;
  const [read, setRead] = useState<{ wish: string; page: PageOf<AuditEntry> } | null>(null);
  const [failed, setFailed] = useState<{ wish: string; error: unknown } | null>(null);
  const more = useAction();
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const stop = new AbortController();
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
  }, [id, q, failuresOnly, wish, isRunning, finishedAt, attempt]);

  const { items = [], nextAfter = null } = read?.page ?? {};
  const error = failed?.wish === wish ? failed.error : null;
  const isOld = read?.wish !== wish;

  function loadMore() {
    void more.run(() => getAudit(id, { q, failuresOnly, after: nextAfter! }), (next) => {
      flushSync(() => setRead((last) => (last?.wish === wish ? { wish, page: { ...next, items: [...last.page.items, ...next.items] } } : last)));
      list.current?.querySelectorAll<HTMLElement>("tbody tr")[items.length]?.focus(); // the button is far below now, or gone
    });
  }

  const nothing = q ? `No ${failuresOnly ? "failed " : ""}message fits this search.`
    : failuresOnly ? "No message failed."
    : isRunning ? "No message is in the log yet."
    : "No message is in the log.";
  const says = error || (isOld && !read) ? "" : isOld ? "Searching…" : items.length ? `${nextAfter ? "The first " : ""}${count(items.length, "message")}.` : nothing;

  return (
    <section className="space-y-3">
      <div>
        <h3 className="font-semibold">Message log</h3>
        <p className="text-sm text-fg-muted">
          Every message and what became of it.
          {storeSubjects ? "" : " This migration does not store subjects, so the log shows the ID of each message."}
          {isRunning ? " Messages that are copied from now on appear here when the run ends." : ""}
          {missing ? ` ${missing.toLocaleString()} of the copied messages ${missing === 1 ? "is" : "are"} not at the destination any more. The log cannot tell which.` : ""}
        </p>
      </div>
      <div className="flex flex-wrap items-end gap-x-4 gap-y-2">
        <div className="w-full space-y-1.5 sm:w-80">
          <label htmlFor="log-search" className="text-sm font-medium">Search by {storeSubjects ? "subject, " : ""}folder or message ID</label>
          <Input ref={search} id="log-search" type="search" autoComplete="off" spellCheck={false} maxLength={500} value={text} onChange={(event) => setText(event.target.value)} />
        </div>
        <label className="flex min-h-9 items-center gap-2 text-sm">
          <input type="checkbox" checked={failuresOnly} onChange={(event) => setFailuresOnly(event.target.checked)} className="size-4 accent-accent-hover" />
          Only failed messages
        </label>
      </div>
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
          <AuditTable entries={items} isRunning={isRunning} hasSubjects={storeSubjects} sources={sources} isMissing={missing > 0} />
        </div>
      ) : null}
      {more.error ? <ErrorAlert {...errorAlertProps(more.error)} /> : null}
      {nextAfter && !isOld && !error ? (
        <Button type="button" variant="outline" size="sm" aria-disabled={more.busy} onClick={loadMore}>{more.busy ? "Loading…" : "Load more"}</Button>
      ) : null}
    </section>
  );
}
