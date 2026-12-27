import { useId, useState } from "react";
import type { Migration } from "../api/types";
import { day } from "../wizard/format";
import { RunAgain, type RunAgainProps } from "./RunAgain";

/** A copy that has ended can be the first pass of a switch. A check and repair is not, and neither is a run that stopped. */
export const canPassAgain = ({ mode, status, dataDeletedAt }: Migration) => mode === "migrate" && (status === "Completed" || status === "Partial") && !dataDeletedAt;

/** The button that starts a new run. Every sentence that leads to it has these words. */
export const againLabel = (job: Migration) => (canPassAgain(job) ? "Run a second pass" : "Run again");

/** What the end date leaves out, as soon as it has passed. */
export const outsideText = ({ before }: Migration, now: number) =>
  before !== null && Date.parse(before) <= now ? `Mail from ${day(before)} on is outside this migration.` : "";

type Props = Omit<RunAgainProps, "action" | "label" | "describedBy"> & {
  /** What a new run is for now. */
  purpose: string;
  /** Messages that a person has to save or to compare fail in each pass. */
  isByHand: boolean;
};

/** How a person moves the mail for good: the steps around the switch, the button, and what a second pass does not do. */
export function SecondPass({ purpose, isByHand, ...button }: Props) {
  const { job } = button;
  const id = useId();
  const [now] = useState(Date.now);
  const old = job.mailboxCount > 1 ? "old mailboxes" : "old mailbox";
  const last = job.keepSecretsUntil !== null && Date.parse(job.keepSecretsUntil) > now ? day(job.keepSecretsUntil) : null;
  return (
    <section aria-labelledby={`${id}-title`} className="space-y-4 rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)] [overflow-wrap:anywhere]">
      <div className="space-y-1">
        <h4 id={`${id}-title`} className="font-semibold">Before you switch to the new {job.mailboxCount > 1 ? "mailboxes" : "mailbox"}</h4>
        <p className="text-sm">Mail keeps arriving in the {old} until your domain points to the new provider.{job.before ? "" : " A second pass copies it."}</p>
      </div>
      {job.before ? (
        <p className="rounded-[var(--radius)] border border-warning-line bg-warning-bg p-3 text-sm">
          A second pass leaves out mail from {day(job.before)} on. Start a new migration for that mail.
        </p>
      ) : null}
      <ol className="list-decimal space-y-2 pl-5 text-sm">
        <li>Some days before the switch, lower the TTL of the MX record to 3,600 seconds or less. The MX record of your domain says where new mail goes.</li>
        <li>
          Run the migration once. You have done this.{" "}
          {last ? `The passwords may stay until ${last}. Until then, a pass asks only for one that is gone or was refused.`
            : "No day is set until which the passwords may stay, so they are deleted when a pass ends, and the next pass asks for them again."}
        </li>
        <li>
          Create every alias, group and shared mailbox {job.to === "graph" ? "in Microsoft 365" : "at the new provider"}. Then change the MX record. New mail now starts to arrive there, and
          mail to an address that does not exist is refused.
        </li>
        <li>From now on, work only in the new {job.mailboxCount > 1 ? "mailboxes" : "mailbox"}. Wait at least 72 hours, and until no new mail arrives in the {old}.</li>
        <li>Press “Run a second pass”. Repeat it until it copies 0 messages and {isByHand ? "no others failed than those named above" : "none failed"}.</li>
        <li>{last ? `The passwords are deleted by themselves on ${last}.` : "The passwords are deleted by themselves when a pass ends."}</li>
      </ol>
      <div className="space-y-3">
        <p id={id} className="text-sm">{button.isMain ? "Recommended now. " : ""}{purpose}</p>
        <RunAgain {...button} action="rerun" label={againLabel(job)} describedBy={id} />
      </div>
      <div className="space-y-1 text-sm text-fg-muted">
        <p className="font-medium text-fg">What a second pass does not do</p>
        <p>
          A second pass copies new messages{job.before ? ` from before ${day(job.before)}` : ""}. It does not carry over that a message was read, moved or deleted in the old mailbox after the first pass. A message that you moved to
          another folder in the old mailbox is copied again into that folder. A message that you deleted for good in the new mailbox is not copied again. It counts as missing, and
          Check and repair brings it back.
        </p>
      </div>
    </section>
  );
}
