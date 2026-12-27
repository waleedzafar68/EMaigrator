import { useState } from "react";
import { explain } from "../api/migrations";
import type { AiExplanation, Explained } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";

/** Codes whose text fits any refusal and does not tell the cause. */
const GENERAL = ["UNKNOWN_ERROR", "GRAPH_REQUEST_REFUSED", "GMAIL_REQUEST_REFUSED", "IMAP_COMMAND_REFUSED"];
/** The server sends no code with other signs to the model: a mail server could have put a name or an address into it. */
const isPlain = (detail: string) => /^[a-z0-9:-]+$/i.test(detail);

/** A guess about a code that the catalogue does not explain. `jobId` is `null` when no model is set up. */
export const AskLocalAi = ({ jobId, error }: { jobId: string | null; error: Explained }) =>
  jobId && GENERAL.includes(error.code) && isPlain(error.detail) ? <Ask jobId={jobId} code={error.detail} /> : null;

function Ask({ jobId, code }: { jobId: string; code: string }) {
  const { run, busy, error } = useAction();
  const [answer, setAnswer] = useState<AiExplanation | null>(null);
  return (
    <div className="space-y-2 pt-1">
      <Button
        type="button" variant="outline" size="sm" className="print:hidden" aria-disabled={busy}
        onClick={() => {
          if (busy) return;
          setAnswer(null);
          void run(() => explain(jobId, { code }), setAnswer);
        }}
      >
        {busy ? "Asking the local AI…" : "Ask the local AI"}
      </Button>
      <div role="status" className="space-y-1 empty:hidden">
        {!answer ? null : !answer.ok ? "The model gave no usable answer." : (
          <>
            <p className="text-fg-muted">Suggestion from a local AI model. Not checked. It changes nothing.</p>
            <p>{answer.cause}</p>
            <p>{answer.advice}</p>
          </>
        )}
      </div>
      {error ? <ErrorAlert {...errorAlertProps(error)} /> : null}
    </div>
  );
}
