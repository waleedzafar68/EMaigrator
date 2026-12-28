import { Fragment, type ReactNode, useEffect, useMemo, useState } from "react";
import { flushSync } from "react-dom";
import type { MailboxProgress, MailboxStatus, Migration } from "../api/types";
import { HelpLink } from "../components/ErrorAlert";
import { Field, SelectField } from "../components/Field";
import { StatusChip, statusText } from "../components/StatusChip";
import { Button } from "../components/ui/button";
import { count, doneOf } from "./format";
import { isLive } from "./ResumeStep";

const HEADS = ["Mailbox", "Status", "Messages", "Failed messages"]; // a phone shows the first two

/** More would make each change of the run slow. */
const PART = 200;
/** A shorter list is seen at a glance. */
const SHORT = 10;

/** What needs a person first, then what works, then what has ended. */
const ORDER: MailboxStatus[] = ["Failed", "Partial", "Running", "Pending", "Completed", "Cancelled"];
const rank = ({ status, throttledUntil }: MailboxProgress) => ORDER.indexOf(status) - (status === "Running" && throttledUntil ? 0.5 : 0);

function inOrder(mailboxes: MailboxProgress[]) {
  const all = mailboxes.map((box) => ({ box, rank: rank(box), name: box.source.toLowerCase() }));
  return all.sort((a, b) => a.rank - b.rank || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0)).map(({ box }) => box);
}

const rowOf = (id: string) => `mailbox-${id}`;

/** Of the table on the page: draws a row that its filter or its length hides. */
let show: ((id: string) => void) | null = null;

/** Leads to the row of a mailbox. The address stays as it is, because a new one is a new visit and reads the job again. */
export const RowLink = ({ id, children }: { id: string; children: ReactNode }) => (
  <a
    href={`#${rowOf(id)}`} className="text-accent-hover underline [overflow-wrap:anywhere]"
    onClick={(event) => {
      event.preventDefault();
      if (!document.getElementById(rowOf(id))) flushSync(() => show?.(id));
      document.getElementById(rowOf(id))?.focus();
    }}
  >
    {children}
  </a>
);

/** A long one breaks before its "@" first. */
export const Address = ({ children }: { children: string }) =>
  children.split(/(?=@)/).map((part, i) => <Fragment key={i}>{i ? <wbr /> : null}{part}</Fragment>);

export function MailboxTable({ job, mailboxes }: { job: Migration; mailboxes: MailboxProgress[] }) {
  const [status, setStatus] = useState("");
  const [search, setSearch] = useState("");
  const [most, setMost] = useState(PART);
  const all = useMemo(() => inOrder(mailboxes), [mailboxes]);
  useEffect(() => {
    show = (id) => {
      setStatus("");
      setSearch("");
      setMost((last) => Math.max(last, all.findIndex((box) => box.id === id) + 1));
    };
    return () => { show = null; };
  }, [all]);
  const wanted = search.trim().toLowerCase();
  const found = all.filter((box) => (!status || box.status === status) && (!wanted || `${box.source}\n${box.dest}`.toLowerCase().includes(wanted)));
  const failed = mailboxes.flatMap((box) => (box.status === "Failed" && box.error ? [box.error] : []));
  const guide = failed.length > 1 && failed[0].helpUrl && failed.every(({ code, helpUrl }) => code === failed[0].code && helpUrl === failed[0].helpUrl) ? failed[0] : null;

  /** The last press takes the button away, and the focus with it. The new rows begin where the button was. */
  function showMore() {
    const next = found[most];
    flushSync(() => setMost(most + PART));
    if (found.length <= most + PART) document.getElementById(rowOf(next.id))?.focus({ preventScroll: true });
  }

  const states = ORDER.map((state) => [state, all.filter((box) => box.status === state).length] as const)
    .filter(([state, boxes]) => boxes || state === status);
  return (
    <div className="space-y-3">
      {all.length > SHORT ? (
        <div className="grid gap-3 sm:grid-cols-2">
          <Field name="search" label="Search mailboxes" type="search" autoComplete="off" required={false} value={search} onChange={(e) => setSearch(e.target.value)} />
          <SelectField
            name="status" label="Status" value={status} onChange={(e) => setStatus(e.target.value)}
            options={[["", `All (${all.length.toLocaleString()})`], ...states.map(([state, boxes]): [string, string] => [state, `${statusText({ status: state, mode: job.mode })} (${boxes.toLocaleString()})`])]}
          />
          <p role="status" className="text-sm text-fg-muted sm:col-span-2">
            {status || wanted ? `${found.length.toLocaleString()} of ${count(all.length, "mailbox")}` : count(all.length, "mailbox")}
          </p>
        </div>
      ) : null}
      {guide && job.status !== "Failed" ? ( // then the box above has the reason and the guide
        <div className="text-sm">
          {guide.suggestion ? <p>All failed mailboxes: {guide.suggestion}</p> : null}
          <HelpLink href={guide.helpUrl!}>Read the guide for the failed mailboxes</HelpLink>
        </div>
      ) : null}
      <Rows job={job} mailboxes={found.slice(0, most)} hasGuide={guide !== null} />
      {found.length > most ? (
        <div className="flex flex-wrap items-center gap-3">
          <Button type="button" variant="outline" onClick={showMore}>Show more</Button>
          <p className="text-sm text-fg-muted">The first {most.toLocaleString()} of {count(found.length, "mailbox")}.</p>
        </div>
      ) : null}
    </div>
  );
}

/** `hasGuide`: what to do about the failed ones stands above the table. */
function Rows({ job, mailboxes, hasGuide }: { job: Migration; mailboxes: MailboxProgress[]; hasGuide: boolean }) {
  return (
    <div role="region" aria-label="Mailboxes" tabIndex={0} className="overflow-x-auto rounded-[var(--radius)] border border-border bg-surface-raised">
      <table className="w-full text-left text-sm">
        <caption className="px-3 pt-3 pb-1 text-left font-medium">Mailboxes</caption>
        <thead>
          <tr className="border-b border-border text-xs text-fg-muted max-sm:sr-only">
            {HEADS.map((head, i) => <th key={head} scope="col" className={`px-3 py-2 font-medium ${i > 1 ? "max-sm:hidden" : ""}`}>{head}</th>)}
          </tr>
        </thead>
        <tbody>
          {mailboxes.map((mailbox) => {
            const { id, source, dest, status, total, failed, currentFolder, throttledUntil, error } = mailbox;
            const isOpen = status === "Pending" || status === "Running";
            const waitsUntil = job.status === "Running" && !job.cancelling ? throttledUntil : null;
            const chip = (waiting: boolean) => <StatusChip status={isOpen && job.status === "Paused" ? "Paused" : status} mode={job.mode} cancelling={isOpen && job.cancelling} waiting={waiting} />;
            const isAbove = hasGuide && status === "Failed";
            const uncounted = total > 0 ? null : isOpen ? "Not counted yet" : status === "Failed" || status === "Cancelled" ? "Not counted" : null;
            return (
              <tr key={id} id={rowOf(id)} tabIndex={-1} className="border-b border-border align-top last:border-0 max-sm:block max-sm:py-2 [&>*]:px-3 max-sm:[&>*]:py-0.5 sm:[&>*]:py-2">
                <th scope="row" className="font-normal max-sm:block sm:min-w-64 [overflow-wrap:anywhere]">
                  <p className="font-medium"><Address>{source}</Address></p>
                  <p className="text-fg-muted">to <Address>{dest}</Address></p>
                </th>
                <td className="max-sm:block max-sm:[&_span]:whitespace-normal sm:min-w-40">
                  {waitsUntil && isOpen ? <Waiting key={`chip ${waitsUntil}`} until={waitsUntil}>{(time) => chip(time !== null)}</Waiting> : chip(false)}
                  <p className="mt-1 sm:hidden">{uncounted ?? `${doneOf(mailbox).toLocaleString()} of ${count(total, "message")}`}</p>
                  {failed ? <p className="sm:hidden">{failed.toLocaleString()} failed</p> : null}
                  {status === "Partial" && isLive(job) ? (
                    <p className="mt-1">{failed ? "Some messages failed" : "Some mail may be missing"}. The results show why when this run has ended.</p>
                  ) : null}
                  {currentFolder?.length ? <p className="mt-1 text-fg-muted [overflow-wrap:anywhere]">{status === "Failed" ? "Folder in the new mailbox" : "Folder"}: <bdi>{currentFolder.join(" › ")}</bdi></p> : null}
                  {waitsUntil ? (
                    <Waiting key={waitsUntil} until={waitsUntil}>
                      {(time) => (!time ? null : isOpen && error ? (
                        <div className="mt-1 space-y-1">
                          <p>{error.diagnosis} The program tries again by itself. Next try: {time}. {error.suggestion}</p>
                          {error.helpUrl ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
                        </div>
                      ) : <p className="mt-1">Waiting for the mail server until {time}</p>)}
                    </Waiting>
                  ) : null}
                  {error && !isOpen ? (
                    <div className="mt-1 space-y-1">
                      <p>{error.diagnosis}{isAbove ? null : ` ${error.suggestion}`}</p>
                      {error.helpUrl && !isAbove ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
                    </div>
                  ) : null}
                </td>
                <td className="mono whitespace-nowrap max-sm:hidden">{uncounted ?? `${doneOf(mailbox).toLocaleString()} of ${total.toLocaleString()}`}</td>
                <td className="mono max-sm:hidden">{uncounted && !failed ? "–" : failed.toLocaleString()}</td>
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
