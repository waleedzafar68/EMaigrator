import { useEffect, useState } from "react";
import type { MailboxProgress, Migration } from "../api/types";
import { HelpLink } from "../components/ErrorAlert";
import { StatusChip } from "../components/StatusChip";
import { doneOf } from "./format";

const HEADS = ["Source", "Status", "Messages", "Failed", "Folder", "Destination"]; // a phone shows the first two

export function MailboxTable({ job, mailboxes }: { job: Migration; mailboxes: MailboxProgress[] }) {
  return (
    <div role="region" aria-label="Mailboxes" tabIndex={0} className="overflow-x-auto rounded-[var(--radius)] border border-border bg-surface-raised">
      <table className="w-full text-left text-sm">
        <caption className="px-3 pt-3 pb-1 text-left font-medium">Mailboxes</caption>
        <thead>
          <tr className="border-b border-border text-xs text-fg-muted">
            {HEADS.map((head) => <th key={head} scope="col" className="px-3 py-2 font-medium">{head}</th>)}
          </tr>
        </thead>
        <tbody>
          {mailboxes.map((mailbox) => {
            const { id, source, dest, status, total, failed, currentFolder, throttledUntil, error } = mailbox;
            const isOpen = status === "Pending" || status === "Running";
            return (
              <tr key={id} className="border-b border-border align-top last:border-0 [&>*]:px-3 [&>*]:py-2">
                <th scope="row" className="min-w-32 font-medium [overflow-wrap:anywhere]">{source}</th>
                <td className="min-w-40">
                  <StatusChip status={isOpen && job.status === "Paused" ? "Paused" : status} mode={job.mode} cancelling={isOpen && job.cancelling} />
                  {throttledUntil ? <Waiting key={throttledUntil} until={throttledUntil} /> : null}
                  {error ? (
                    <div className="mt-1 space-y-1">
                      <p>{error.diagnosis}</p>
                      <p>{error.suggestion}</p>
                      {error.helpUrl ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
                    </div>
                  ) : null}
                </td>
                <td className="mono whitespace-nowrap">
                  {isOpen && total === 0 ? "Not counted yet" : `${doneOf(mailbox).toLocaleString()} of ${total.toLocaleString()}`}
                </td>
                <td className="mono">{failed.toLocaleString()}</td>
                <td className="min-w-32 [overflow-wrap:anywhere]"><span dir="auto">{currentFolder?.join(" › ")}</span></td>
                <td className="min-w-32 [overflow-wrap:anywhere]">{dest}</td>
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
  useEffect(() => {
    const timer = setTimeout(() => setIsOver(true), Date.parse(until) - Date.now());
    return () => clearTimeout(timer);
  }, [until]);
  if (isOver) return null;
  const time = new Date(until).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });
  return <p className="mt-1">Waiting for the mail server until {time}</p>;
}
