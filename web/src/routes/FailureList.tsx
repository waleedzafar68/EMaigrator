import type { Results } from "../api/types";
import { ExplainedAlert } from "../components/ErrorAlert";
import { count } from "../wizard/format";

/** Why messages failed, one entry for each reason. */
export function FailureList({ failures }: { failures: Results["failures"] }) {
  if (!failures.length) return null;
  return (
    <section className="space-y-3">
      <h3 className="font-semibold">Why messages failed</h3>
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
