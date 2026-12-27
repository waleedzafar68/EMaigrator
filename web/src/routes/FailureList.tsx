import type { Results } from "../api/types";
import { ExplainedAlert } from "../components/ErrorAlert";
import { count } from "../wizard/format";

/** A new run tries such a message again, and it is still too large. */
export const isTooLarge = ({ error }: Results["failures"][number]) => error.code.endsWith("MESSAGE_TOO_LARGE");
/** The admin of the new mailbox can raise this limit, and none of the others. */
const isRaisable = ({ error }: Results["failures"][number]) => error.code === "GRAPH_MESSAGE_TOO_LARGE" && error.detail !== "graph:too-large";

interface Props {
  failures: Results["failures"];
  /** How many the log shows. `null` when it can also hold some of an earlier run. */
  total: number | null;
  /** The page has the button "Run again". */
  hasRunAgain: boolean;
  /** Shows them in the message log. */
  onShow: () => void;
}

/** Why messages failed, one entry for each reason. */
export function FailureList({ failures, total, hasRunAgain, onShow }: Props) {
  if (!failures.length) return null;
  return (
    <section className="space-y-3">
      <div>
        <h3 id="why-failed" tabIndex={-1} className="font-semibold outline-none!">Why messages failed</h3>
        <button type="button" onClick={onShow} className="min-h-6 text-sm text-accent-hover underline print:hidden">
          Show the {total === null ? "failed messages" : count(total, "failed message")}
        </button>
      </div>
      <ul className="space-y-3">
        {failures.map((failure) => (
          <li key={failure.error.detail}>
            <ExplainedAlert
              error={{ ...failure.error, diagnosis: `${count(failure.count, "message")}: ${failure.error.diagnosis}` }} isQuiet
              advice={hasRunAgain && isTooLarge(failure) ? <p>Run again does not help here{isRaisable(failure) ? ", unless the size limit of the new mailbox was raised" : ""}.</p> : null}
            />
          </li>
        ))}
      </ul>
    </section>
  );
}
