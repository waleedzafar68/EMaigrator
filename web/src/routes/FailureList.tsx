import type { Results } from "../api/types";
import { ExplainedAlert } from "../components/ErrorAlert";
import { count } from "../wizard/format";

/** Why messages failed, one entry for each reason. */
export function FailureList({ failures }: { failures: Results["failures"] }) {
  if (!failures.length) return null;
  return (
    <section className="space-y-3">
      <div>
        <h3 id="why-failed" tabIndex={-1} className="font-semibold outline-none!">Why messages failed</h3>
        <p className="text-sm text-fg-muted">To see which messages, choose “Only failed messages” in the message log below.</p>
      </div>
      <ul className="space-y-3">
        {failures.map(({ error, count: messages }) => (
          <li key={error.detail} className="space-y-1">
            <p className="text-sm font-medium">{count(messages, "message")}</p>
            <ExplainedAlert error={error} isQuiet />
          </li>
        ))}
      </ul>
    </section>
  );
}
