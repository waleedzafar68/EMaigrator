import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { AlertTriangle, Download, Trash2 } from "lucide-react";
import { ApiError } from "../api/client";
import { deleteData, reportUrl } from "../api/migrations";
import type { Migration } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button, buttonVariants } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { localDay } from "../wizard/format";
import { againLabel, outsideText } from "./SecondPass";

interface Props {
  job: Migration;
  /** The page has a message log and folder numbers, and so a report. */
  hasLog: boolean;
  /** When the log is deleted by itself. */
  keptUntil: string | null;
  /** By the rule of the results page: something is open, and after the deletion it can no longer name it. */
  warning: { isByHand: boolean } | null;
  /** A second pass would still copy something. */
  needsPass: boolean;
  /** The name of the box of the log that shows the failed messages, when some failed. */
  failedBox: string | null;
  /** Reads the job now. */
  onAsk: () => void;
  /** The records are gone. `isNow`: by this button, not before it. */
  onDeleted: (isNow: boolean) => void;
}

/** A held Enter clicks again and again. */
const once = (event: KeyboardEvent) => { if (event.repeat && event.key === "Enter") event.preventDefault(); };

/** "Delete my data" for a job that has ended: a button, and a panel that asks once. */
export function DeleteData({ job, hasLog, keptUntil, warning, needsPass, failedBox, onAsk, onDeleted }: Props) {
  const [isAsking, setIsAsking] = useState(false);
  const [now] = useState(Date.now);
  const { run, busy, error, forget } = useAction();
  const opener = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const wasAsking = useRef(false);
  const warningId = useId();
  const finalId = useId();
  useEffect(() => {
    // A scroll could put the red button under the pointer, where a slow second click hits it.
    if (isAsking) panel.current?.focus({ preventScroll: true });
    else if (wasAsking.current) opener.current?.focus(); // it is back only now
    wasAsking.current = isAsking;
  }, [isAsking]);

  const close = () => {
    if (busy) return; // the server is at work, and its answer has to be seen
    forget();
    setIsAsking(false);
  };
  const remove = () => void run(async () => {
    let isNow = true;
    try {
      await deleteData(job.id);
    } catch (failure) {
      if (!(failure instanceof ApiError && failure.code === "DATA_DELETED")) {
        onAsk(); // the job is not as this page shows it, or the answer of a deletion was lost
        throw failure;
      }
      isNow = false;
    }
    onDeleted(isNow); // here and not as `done`, which is left out when the panel has gone
  });

  const until = keptUntil && Date.parse(keptUntil) > now ? keptUntil : null; // the server can come to it some time after that day
  const boxes = job.isBatch ? "mailboxes" : "mailbox";
  const neverRan = job.status === "Cancelled" && !job.startedAt;

  return (
    <div className="space-y-3 print:hidden">
      <p className="max-w-prose">
        {!hasLog ? "Here you can delete any folder names, passwords and keys that are stored for this migration. No mail is deleted."
          : until ? `The message log and the folder numbers are kept until ${localDay(until)}. They are in your own database, readable for anyone who can open it. Here you can delete them earlier, with any stored passwords and keys. No mail is deleted.`
          : "Here you can delete the message log, the folder numbers and any stored passwords and keys of this migration. No mail is deleted."}
      </p>
      {isAsking ? (
        <div
          ref={panel} role="group" aria-label="Delete the stored records" tabIndex={-1}
          onKeyDown={(event) => { if (event.key === "Escape") close(); }}
          className="space-y-4 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] [&_p]:max-w-prose"
        >
          {warning ? (
            <div id={warningId} className="flex items-start gap-2">
              <AlertTriangle size={16} aria-hidden className="mt-1 shrink-0 text-warning" />
              <div className="min-w-0 space-y-1">
                <p className="font-semibold">This page cannot confirm that all mail was copied. Keep the old {boxes} for now.</p>
                <p>
                  After the deletion, this page can no longer show which messages and folders you still have to look at.
                  {warning.isByHand ? "" : " To copy what is missing, you would then have to start a new migration."}
                </p>
              </div>
            </div>
          ) : null}
          <div>
            <p id={finalId} className="font-semibold">This cannot be undone. This migration cannot run {neverRan ? "" : "again "}afterwards.</p>
            {needsPass && !outsideText(job, now) ? <p>If new mail has arrived in the old {boxes} since this run, choose {againLabel(job)} first.</p> : null}
          </div>
          {hasLog ? (
            <div className="space-y-2">
              <p>Save the report first. It cannot be made after the deletion, and it does not list single messages.</p>
              <div className="flex flex-wrap gap-2">
                {([["pdf", "Report to print (PDF)"], ["csv", "Report as a table (CSV)"]] as const).map(([format, text]) => (
                  // `download`: a refusal does not take the place of the page. The second click of a double click on the button before does nothing.
                  <a
                    key={format} href={reportUrl(job.id, format)} download className={buttonVariants({ variant: "outline" })}
                    onClick={(event) => { if (event.detail > 1) event.preventDefault(); else onAsk(); }}
                    onAuxClick={({ button }) => { if (button === 1) onAsk(); }}
                  >
                    <Download aria-hidden /> {text}
                  </a>
                ))}
              </div>
              {!warning ? null : failedBox
                ? <p>To keep the list of failed messages, tick {failedBox} under Message log and empty the search. Press Load more until the button is gone, then print this page.</p>
                : <p>To keep a list of messages, print this page. Empty the search first, and press Load more under Message log until you see all that you need.</p>}
            </div>
          ) : null}
          <div>
            <p className="font-semibold">This is deleted:</p>
            <ul className="list-disc pl-5">
              {hasLog ? <li>the whole message log{job.storeSubjects ? ", with the subjects that are still stored" : ""}</li> : null}
              <li>{hasLog ? "the folder names and the folder numbers" : "any folder names"}</li>
              {job.includeFolders.length || job.excludeFolders.length ? <li>your choice of folders</li> : null}
              <li>any stored passwords and keys of this migration</li>
            </ul>
          </div>
          <div>
            <p className="font-semibold">This stays:</p>
            <ul className="list-disc pl-5">
              <li>the {job.isBatch ? "" : "two "}mailbox addresses{neverRan ? "" : ", the totals of each mailbox"} and the other settings</li>
              <li>the old records in any backups of the EMaigrator database, until you delete those backups</li>
            </ul>
          </div>
          {error ? <ErrorAlert {...errorAlertProps(error)} /> : null}
          <div className="flex flex-wrap gap-2">
            <Button
              type="button" variant="destructive" aria-disabled={busy} aria-describedby={warning ? `${warningId} ${finalId}` : finalId}
              onKeyDown={once} onClick={(event) => { if (event.detail <= 1) remove(); }}
            >
              {busy ? "Deleting…" : "Delete for good"}
            </Button>
            <Button type="button" variant="outline" aria-disabled={busy} onKeyDown={once} onClick={close}>Keep the records</Button>
          </div>
        </div>
      ) : (
        <Button ref={opener} type="button" variant="outline" onKeyDown={once} onClick={() => { onAsk(); setIsAsking(true); }}>
          <Trash2 aria-hidden /> Delete the stored records…
        </Button>
      )}
    </div>
  );
}
