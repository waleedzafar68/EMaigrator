import { Fragment, type ReactNode, useEffect, useState } from "react";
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

/** A long one breaks before its "@" first. */
const Address = ({ children }: { children: string }) =>
  children.split(/(?=@)/).map((part, i) => <Fragment key={i}>{i ? <wbr /> : null}{part}</Fragment>);

export function MailboxTable({ job, mailboxes }: { job: Migration; mailboxes: MailboxProgress[] }) {
  const hasFolder = mailboxes.some(({ currentFolder }) => currentFolder?.length);
  return (
    <div role="region" aria-label="Mailboxes" tabIndex={0} className="overflow-x-auto rounded-[var(--radius)] border border-border bg-surface-raised">
      <table className="w-full text-left text-sm">
        <caption className="px-3 pt-3 pb-1 text-left font-medium">Mailboxes</caption>
        <thead>
          <tr className="border-b border-border text-xs text-fg-muted max-sm:sr-only">
            {HEADS.filter((head) => hasFolder || head !== "Folder").map((head, i) => <th key={head} scope="col" className={`px-3 py-2 font-medium ${i > 1 ? "max-sm:hidden" : ""}`}>{head}</th>)}
          </tr>
        </thead>
        <tbody>
          {mailboxes.map((mailbox) => {
            const { id, source, dest, status, total, failed, currentFolder, throttledUntil, error } = mailbox;
            const isOpen = status === "Pending" || status === "Running";
            const uncounted = total > 0 ? null : isOpen ? "Not counted yet" : status === "Failed" || status === "Cancelled" ? "Not counted" : null;
            return (
              <tr key={id} id={rowOf(id)} tabIndex={-1} className="border-b border-border align-top last:border-0 max-sm:block max-sm:py-2 [&>*]:px-3 max-sm:[&>*]:py-0.5 sm:[&>*]:py-2">
                <th scope="row" className="font-medium max-sm:block sm:min-w-32 [overflow-wrap:anywhere]"><Address>{source}</Address></th>
                <td className="max-sm:block max-sm:[&_span]:whitespace-normal sm:min-w-40">
                  <StatusChip status={isOpen && job.status === "Paused" ? "Paused" : status} mode={job.mode} cancelling={isOpen && job.cancelling} />
                  <p className="mt-1 sm:hidden">{uncounted ?? `${doneOf(mailbox).toLocaleString()} of ${count(total, "message")}`}</p>
                  {failed ? <p className="sm:hidden">{failed.toLocaleString()} failed</p> : null}
                  {throttledUntil && job.status === "Running" && !job.cancelling ? (
                    <Waiting key={throttledUntil} until={throttledUntil}>
                      {(time) => (time ? <p className="mt-1">Waiting for the mail server until {time}</p> : null)}
                    </Waiting>
                  ) : null}
                  {error ? (
                    <div className="mt-1 space-y-1">
                      <p>{error.diagnosis}</p>
                      <p>{error.suggestion}</p>
                      {error.helpUrl ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
                    </div>
                  ) : null}
                </td>
                <td className="mono max-sm:hidden">{uncounted ?? `${doneOf(mailbox).toLocaleString()} of ${total.toLocaleString()}`}</td>
                <td className="mono max-sm:hidden">{failed.toLocaleString()}</td>
                {hasFolder ? <td className="min-w-24 max-sm:hidden [overflow-wrap:anywhere]"><span dir="auto">{currentFolder?.join(" › ")}</span></td> : null}
                <td className="min-w-32 max-sm:hidden [overflow-wrap:anywhere]"><Address>{dest}</Address></td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** The time until which a mail server lets us wait. `null` when it has come, also when the server tells nothing new. */
export function Waiting({ until, children }: { until: string; children: (time: string | null) => ReactNode }) {
  const [isOver, setIsOver] = useState(() => Date.parse(until) <= Date.now());
  const [today] = useState(() => new Date().toDateString());
  useEffect(() => {
    const timer = setTimeout(() => setIsOver(true), Date.parse(until) - Date.now());
    return () => clearTimeout(timer);
  }, [until]);
  if (isOver) return children(null);
  const end = new Date(until);
  const day = end.toDateString() === today ? "" : `${end.toLocaleDateString("en-GB", { day: "numeric", month: "long" })}, `;
  return children(`${day}${end.toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}`);
}
