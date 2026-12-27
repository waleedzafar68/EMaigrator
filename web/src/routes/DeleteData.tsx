import { useEffect, useRef, useState } from "react";
import { AlertTriangle, Download, Trash2 } from "lucide-react";
import { ApiError } from "../api/client";
import { deleteData, reportUrl } from "../api/migrations";
import type { MailboxProgress, Migration, Results } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";

interface Props {
  job: Migration;
  /** `null` when the job never ran: it has no report then. */
  results: Results | null;
  mailboxes: MailboxProgress[];
  /** The records are gone, by this button or before it. */
  onDeleted: () => void;
}

/** "Delete my data" for a job that has ended: a button, and a panel that asks once. */
export function DeleteData({ job, results, mailboxes, onDeleted }: Props) {
  const [isAsking, setIsAsking] = useState(false);
  const { run, busy, error, forget } = useAction();
  const opener = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => { if (isAsking) panel.current?.focus(); }, [isAsking]);

  const close = () => {
    if (busy) return; // the server is at work, and its answer has to be seen
    forget();
    setIsAsking(false);
    opener.current?.focus();
  };
  const remove = () => void run(async () => {
    try {
      await deleteData(job.id);
    } catch (failure) {
      if (!(failure instanceof ApiError && failure.code === "DATA_DELETED")) throw failure;
    }
  }, onDeleted);

  const { from, to } = job.connections;
  const goes = [
    "the folder names",
    job.includeFolders.length || job.excludeFolders.length ? "the folder filter" : null,
    "the message ids",
    job.storeSubjects ? "the subjects" : null,
    from?.hasSecret || to?.hasSecret || mailboxes.some(({ hasSecret }) => hasSecret) ? "the stored passwords" : null,
  ].filter((part) => part !== null);
  // What the page can name now, and not after the deletion.
  const isOpen = results !== null && (results.counts.failed > 0 || (results.matched !== true && results.folders.length > 0));

  return (
    <div className="space-y-3 print:hidden">
      <Button
        ref={opener} type="button" variant="outline" aria-expanded={isAsking}
        onClick={() => (isAsking ? panel.current?.focus() : setIsAsking(true))}
      >
        <Trash2 aria-hidden /> Delete the records now
      </Button>
      {isAsking ? (
        <div
          ref={panel} role="group" aria-label="Delete the records" tabIndex={-1}
          onKeyDown={(event) => { if (event.key === "Escape") close(); }}
          className="space-y-3 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] text-sm"
        >
          {isOpen ? (
            <p className="flex items-start gap-2">
              <AlertTriangle size={16} aria-hidden className="mt-0.5 shrink-0 text-warning" />
              <strong className="font-semibold">Messages are still open in this migration. After the deletion this page can no longer say which ones.</strong>
            </p>
          ) : null}
          {results ? (
            <div>
              <p>The report cannot be made after the deletion. Download it first:</p>
              <p className="flex flex-wrap gap-x-5 gap-y-1">
                {([["pdf", "Report to print (PDF)"], ["csv", "Report as a table (CSV)"]] as const).map(([format, text]) => (
                  // `download`: a refusal does not take the place of the page.
                  <a key={format} href={reportUrl(job.id, format)} download className="inline-flex min-h-6 items-center gap-1.5 text-accent-hover underline">
                    <Download size={14} aria-hidden /> {text}
                  </a>
                ))}
              </p>
            </div>
          ) : null}
          <p>
            This deletes {goes.slice(0, -1).join(", ")} and {goes.at(-1)} of this migration from the EMaigrator database. It does not touch any mail.{" "}
            {job.isBatch ? "The mailbox addresses" : "The two mailbox addresses"}, the counts and the other settings stay, so that this page still works.{" "}
            Backups of the database keep the old records until you delete them. This migration cannot run again afterwards.
          </p>
          {error ? <ErrorAlert {...errorAlertProps(error)} /> : null}
          <div className="flex flex-wrap gap-2">
            <Button type="button" variant="destructive" aria-disabled={busy} onClick={remove}>{busy ? "Deleting…" : "Delete the records"}</Button>
            <Button type="button" variant="outline" aria-disabled={busy} onClick={close}>Cancel</Button>
          </div>
        </div>
      ) : null}
    </div>
  );
}
