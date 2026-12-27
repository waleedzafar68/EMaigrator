import { type ReactNode, useEffect, useState } from "react";
import type { MailboxProgress, Migration } from "../api/types";
import { HelpLink } from "../components/ErrorAlert";
import { StatusChip } from "../components/StatusChip";
import { count, doneOf } from "./format";

const HEADS = ["Source", "Status", "Messages", "Failed messages", "Folder", "Destination"]; // a phone shows the first two

const rowOf = (id: string) => `mailbox-${id}`;

/** Leads to the row of a mailbox. The address stays as it is, because a new one is a new visit and reads the job again. */
export const RowLink = ({ id, children }: { id: string; children: ReactNode }) => (
  <a
    href={`#${rowOf(id)}`} className="text-accent-hover underline [overflow-wrap:anywhere]"
    onClick={(event) => {
      event.preventDefault();
      document.getElementById(rowOf(id))?.focus();
    }}
  >
    {children}
  </a>
);

export function MailboxTable({ job, mailboxes }: { job: Migration; mailboxes: MailboxProgress[] }) {
  return (
    <div role="region" aria-label="Mailboxes" tabIndex={0} className="overflow-x-auto rounded-[var(--radius)] border border-border bg-surface-raised">
      <table className="w-full text-left text-sm">
        <caption className="px-3 pt-3 pb-1 text-left font-medium">Mailboxes</caption>
        <thead>
          <tr className="border-b border-border text-xs text-fg-muted">
            {HEADS.map((head, i) => <th key={head} scope="col" className={`px-3 py-2 font-medium ${i > 1 ? "max-sm:hidden" : ""}`}>{head}</th>)}
          </tr>
        </thead>
        <tbody>
          {mailboxes.map((mailbox) => {
            const { id, source, dest, status, total, failed, currentFolder, throttledUntil, error } = mailbox;
            const isOpen = status === "Pending" || status === "Running";
            const isCounted = !isOpen || total > 0;
            return (
              <tr key={id} id={rowOf(id)} tabIndex={-1} className="border-b border-border align-top last:border-0 [&>*]:px-3 [&>*]:py-2">
                <th scope="row" className="font-medium max-sm:w-2/5 sm:min-w-32 [overflow-wrap:anywhere]">{source}</th>
                <td className="max-sm:[&_span]:whitespace-normal sm:min-w-40">
                  <StatusChip status={isOpen && job.status === "Paused" ? "Paused" : status} mode={job.mode} cancelling={isOpen && job.cancelling} />
                  <p className="mt-1 sm:hidden">{isCounted ? `${doneOf(mailbox).toLocaleString()} of ${count(total, "message")}` : "Not counted yet"}</p>
                  {failed ? <p className="sm:hidden">{failed.toLocaleString()} failed</p> : null}
                  {throttledUntil && job.status === "Running" && !job.cancelling ? <Waiting key={throttledUntil} until={throttledUntil} /> : null}
                  {error ? (
                    <div className="mt-1 space-y-1">
                      <p>{error.diagnosis}</p>
                      <p>{error.suggestion}</p>
                      {error.helpUrl ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
                    </div>
                  ) : null}
                </td>
                <td className="mono whitespace-nowrap max-sm:hidden">
                  {isCounted ? `${doneOf(mailbox).toLocaleString()} of ${total.toLocaleString()}` : "Not counted yet"}
                </td>
                <td className="mono max-sm:hidden">{failed.toLocaleString()}</td>
                <td className="min-w-24 max-sm:hidden [overflow-wrap:anywhere]"><span dir="auto">{currentFolder?.join(" › ")}</span></td>
                <td className="min-w-32 max-sm:hidden [overflow-wrap:anywhere]">{dest}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** Gone when the time has come, also when the server tells nothing new. */
function Waiting({ until }: { until: string }) {
  const [isOver, setIsOver] = useState(false);
  const [today] = useState(() => new Date().toDateString());
  useEffect(() => {
    const timer = setTimeout(() => setIsOver(true), Date.parse(until) - Date.now());
    return () => clearTimeout(timer);
  }, [until]);
  if (isOver) return null;
  const end = new Date(until);
  const day = end.toDateString() === today ? "" : `${end.toLocaleDateString("en-GB", { day: "numeric", month: "long" })}, `;
  return <p className="mt-1">Waiting for the mail server until {day}{end.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}</p>;
}
