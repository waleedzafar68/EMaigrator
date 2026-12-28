import { useId, useState } from "react";
import { Link } from "react-router-dom";
import type { MailboxProgress, Migration } from "../api/types";
import { day } from "../wizard/format";
import { hasEverySecret, RunAgain, type RunAgainProps } from "./RunAgain";

/** A copy that has ended can be the first pass of a switch. A check and repair is not, and neither is a run that stopped. */
export const canPassAgain = ({ mode, status, dataDeletedAt }: Migration) => mode === "migrate" && (status === "Completed" || status === "Partial") && !dataDeletedAt;

/** It came to its end, with or without failed messages. */
export const hasEnded = ({ status }: MailboxProgress) => status === "Completed" || status === "Partial";

/** The button that starts a new run. Every sentence that leads to it has these words. */
export const againLabel = (job: Migration) => (canPassAgain(job) ? "Run a second pass" : "Run again");

/** What the end date leaves out, as soon as it has passed. */
export const outsideText = ({ before }: Migration, now: number) =>
  before !== null && Date.parse(before) <= now ? `Mail from ${day(before)} on is outside this migration.` : "";

/** Where the steps of the switch stand. */
export const SWITCH = "switch";
export const switchTitle = ({ mailboxCount }: Migration) => `How to switch to the new ${mailboxCount > 1 ? "mailboxes" : "mailbox"}`;

/** What happens to the passwords after the first pass, and when the second one asks for them. */
function passwordText(job: Migration, mailboxes: RunAgainProps["mailboxes"], now: number) {
  const { keepSecretsUntil } = job;
  if (keepSecretsUntil === null) return "The second pass asks for the passwords again, because no day was chosen until which to keep them.";
  if (Date.parse(keepSecretsUntil) <= now) return "The second pass asks for the passwords again, because the day until which they were kept is over.";
  const last = day(keepSecretsUntil);
  return hasEverySecret(job, mailboxes) ? `The passwords are deleted by themselves on ${last}. After that, a second pass asks for them again.`
    : `A second pass asks for each password that is gone. The others are deleted by themselves on ${last}.`;
}

type Props = Omit<RunAgainProps, "action" | "label" | "describedBy"> & {
  /** What a person does before the button, when it is the recommended one. */
  lead: string;
  /** What a new run is for now. */
  purpose: string;
};

/** How a person moves the mail for good: the steps around the switch, the button, and what a second pass does not do. */
export function SecondPass({ lead, purpose, ...button }: Props) {
  const { job } = button;
  const id = useId();
  const [now] = useState(Date.now);
  const boxes = job.mailboxCount > 1 ? "mailboxes" : "mailbox";
  const before = job.before && day(job.before);
  const isOutside = outsideText(job, now) !== "";
  const isDone = button.mailboxes.every(hasEnded);
  const place = job.to === "graph" ? "Microsoft 365" : "the new provider";
  const start = (
    <div className="space-y-3">
      <p id={id} className="max-w-prose">{button.isMain ? `${lead} ` : ""}{purpose}</p>
      <RunAgain {...button} action="rerun" label={againLabel(job)} describedBy={id} />
    </div>
  );
  return (
    <section aria-labelledby={SWITCH} className="space-y-4 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] [overflow-wrap:anywhere]">
      <div className="space-y-1">
        <h4 id={SWITCH} tabIndex={-1} className="font-semibold outline-none!">{switchTitle(job)}</h4>
        <p className="max-w-prose">
          New mail goes to the old {boxes} until your domain points to the new provider. A second pass is one more run{before ? " of this migration." : ": it copies the mail that has arrived since."}
        </p>
      </div>
      {before ? (
        <p className="rounded-[var(--radius)] border border-warning-line bg-warning-bg p-3">
          This migration copies only mail from before {before}. A second pass does not copy newer mail.{isOutside ? "" : " Start a new migration for that mail."}
        </p>
      ) : null}
      {button.isMain ? start : null}
      <ol className="max-w-prose list-decimal space-y-2 pl-6">
        <li>
          Some days before the switch, open the DNS settings of your domain at the company that manages it. Find the MX record: it says where new mail goes. Set its TTL to 3,600 seconds or
          less. The TTL says how long other mail servers remember the old record.
        </li>
        <li>
          Run the migration once.{" "}
          {isDone ? "You have done this." : `This is not done ${job.mailboxCount > 1 ? "for every mailbox yet: use “Run a second pass” for it" : "yet: use “Run a second pass”"} before you go on.`}{" "}
          {passwordText(job, button.mailboxes, now)}
        </li>
        <li>{job.to === "graph" ? "In" : "At"} {place}, create every alias, group and shared mailbox. After the switch, mail to an address that does not exist there is refused.</li>
        <li>Change the MX record to the value that {place} gives you for your domain. New mail now starts to arrive in the new {boxes}.</li>
        <li>From now on, work only in the new {boxes}. Wait at least 72 hours. Then check that no new mail arrives in the old {boxes} any more.</li>
        {isOutside ? (
          <li>
            Do not use “Run a second pass” for the new mail. <Link to="/migrations/new" className="text-accent-hover underline">Start a new migration</Link> for the same {boxes} and leave Only
            mail before empty. Mail that is already there is found and not copied twice. Then go on with the results page of that migration.
          </li>
        ) : (
          <li>
            Press “Run a second pass”. Repeat it until the page shows 0 under Copied. If Failed is not 0 then, do what Why messages failed says. Messages that people deleted on purpose in the
            new {boxes} show as missing. That is all right.
          </li>
        )}
        <li>Do what the top of {isOutside ? "that" : "this"} page says. Save the contacts, calendars and mail rules of the old {boxes}: only mail was copied. Only then delete the old {boxes}.</li>
      </ol>
      {button.isMain ? null : start}
      <div className="max-w-prose space-y-1">
        <p className="font-medium">What a second pass does not do</p>
        <ul className="list-disc space-y-1 pl-6">
          {before ? <li>It does not copy mail from {before} on.</li> : null}
          <li>It does not repeat what you do in the old mailbox after the first run, such as reading or deleting a message.</li>
          <li>If you move a message to another folder in the old mailbox, it is copied again into that folder.</li>
          <li>If you delete a message for good in the new mailbox, it is not copied again. While it is still in the old mailbox, it shows as missing, and Check and repair brings it back.</li>
        </ul>
      </div>
    </section>
  );
}
