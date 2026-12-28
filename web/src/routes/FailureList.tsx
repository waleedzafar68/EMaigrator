import { Info } from "lucide-react";
import type { Explained, Results } from "../api/types";
import { ExplainedAlert, HelpLink } from "../components/ErrorAlert";
import { count } from "../wizard/format";
import { type AskAi, AskLocalAi } from "./AskLocalAi";

/** A new run tries such a message again, and it is still too large. */
export const isTooLarge = ({ error }: Results["failures"][number]) => error.code.endsWith("MESSAGE_TOO_LARGE");
/** The admin of the new mailbox can raise this limit, and none of the others. */
const isRaisable = ({ error }: Results["failures"][number]) => error.code === "GRAPH_MESSAGE_TOO_LARGE" && error.detail !== "graph:too-large";

/**
 * Only a person can bring such a message over or decide to leave it, in the words of the catalog. Not one that a new run can copy. The reports have the same codes.
 */
export const isForHand = (failure: Results["failures"][number]) =>
  isTooLarge(failure) || ["GRAPH_MESSAGE_UNREADABLE", "GRAPH_VIRUS_FOUND", "GRAPH_RECIPIENT_INVALID", "GRAPH_DETAIL_REFUSED", "GRAPH_REQUEST_NOT_UNDERSTOOD", "IMAP_CANNOT_ADD_ATTACHMENT", "GMAIL_CANNOT_ADD_ATTACHMENT"].includes(failure.error.code);

/** After a step that only a person can do. */
export const STAYS = "The page cannot see this, so its warning stays.";

/** Its copy is at the destination or may be there, and only a person can tell what is missing. The codes that the server counts in `toCompare`. */
export const isToCompare = ({ error }: { error: Explained | null }) => ["SAME_MESSAGE_ID", "ATTACHMENTS_DIFFER", "ATTACHMENT_UNREADABLE"].includes(error?.code ?? "");

const HOW = "The message log names the folder and the date of each message. The date is the day on which the message arrived in the old mailbox. "
  + "Open this folder in both mailboxes and look for mail of this day. "
  + "The Message-ID is a code that each message carries. Many mail programs show it in the details or the source of a message.";

interface Props {
  failures: Results["failures"];
  /** How many the log shows. `null` when it can also hold some of an earlier run. */
  total: number | null;
  askAi: AskAi | null;
  /** Shows them in the message log. */
  onShow: () => void;
}

/** Why messages failed, one entry for each reason, and apart from them those that a person has to compare. */
export function FailureList({ failures, total, askAi, onShow }: Props) {
  const toCompare = failures.filter(isToCompare);
  const failed = failures.filter((failure) => !isToCompare(failure));
  return (
    <>
      {failed.length ? (
        <Reasons id="why-failed" heading="Why messages failed" show={total === null || toCompare.length ? "Show the failed messages" : `Show the ${count(total, "failed message")}`} askAi={askAi} onShow={onShow} failures={failed} />
      ) : null}
      {toCompare.length ? <Reasons id="to-compare" heading="Messages to compare by hand" show="Show them in the message log" askAi={askAi} onShow={onShow} failures={toCompare} help={HOW} /> : null}
    </>
  );
}

/** What the page itself adds to the advice of the server. */
function adviceFor(failure: Results["failures"][number]) {
  if (!isForHand(failure)) return null;
  return (
    <>
      <p>When you have followed this advice, this point is done. {STAYS}</p>
      {isTooLarge(failure) ? <p>Another run does not help here{isRaisable(failure) ? ", unless the size limit of the new mailbox was raised" : ""}.</p> : null}
    </>
  );
}

function Reasons({ id, heading, show, askAi, onShow, failures, help }: { id: string; heading: string; show: string; help?: string } & Pick<Props, "failures" | "askAi" | "onShow">) {
  return (
    <section className="space-y-3">
      <div>
        <h3 id={id} tabIndex={-1} className="font-semibold outline-none!">{heading}</h3>
        <button type="button" onClick={onShow} className="min-h-6 text-sm text-accent-hover underline print:hidden">{show}</button>
        {help ? <p className="max-w-prose">{help}</p> : null}
      </div>
      <ul className="space-y-3">
        {failures.map((failure) => (
          <li key={failure.error.detail}>
            <ExplainedAlert
              error={{ ...failure.error, diagnosis: `${count(failure.count, "message")} with this problem: ${failure.error.diagnosis}` }} isQuiet
              advice={adviceFor(failure)}
            >
              <AskLocalAi ask={askAi} error={failure.error} />
            </ExplainedAlert>
          </li>
        ))}
      </ul>
    </section>
  );
}

/** What changed in messages that arrived, one entry for each change. They are no failures, so nothing here asks for a step of its own. */
export function NoteList({ notes }: Pick<Results, "notes">) {
  if (!notes.length) return null;
  return (
    <section className="space-y-3">
      <div>
        <h3 className="font-semibold">Copied, with a change</h3>
        <p className="max-w-prose">This mail was copied and does not count as failed. The change itself asks nothing of you. In the message log, each of these messages has its note.</p>
      </div>
      <ul className="space-y-3">
        {notes.map(({ error, count: number }) => (
          <li key={error.detail} className="flex items-start gap-2 rounded-[6px] border border-border bg-surface-raised p-3 text-sm">
            <Info size={16} className="mt-0.5 shrink-0 text-fg-muted" aria-hidden />
            <div className="min-w-0 max-w-prose space-y-1 [overflow-wrap:anywhere]">
              <p>{count(number, "message")}: {error.diagnosis}</p>
              {error.suggestion ? <p>{error.suggestion}</p> : null}
              {error.helpUrl ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
            </div>
          </li>
        ))}
      </ul>
    </section>
  );
}
