import { useCallback, useRef, useState } from "react";
import { explain } from "../api/migrations";
import type { AiExplanation, Explained } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";

/** Codes whose text fits any refusal and does not tell the cause. `ai.rs` has the same list, and its test compares the two. */
const GENERAL = ["UNKNOWN_ERROR", "GRAPH_REQUEST_REFUSED", "GMAIL_REQUEST_REFUSED", "IMAP_COMMAND_REFUSED"];
/** The server sends no code with other signs to the model: a mail server could have put a name or an address into it. */
const isPlain = (detail: string) => /^[a-z0-9:-]+$/i.test(detail);

/** `isNew`: also when the answer is known. */
export type AskAi = (code: string, isNew: boolean) => Promise<AiExplanation>;

/**
 * Asks about the codes of this job. A small computer needs long for an answer, and many folders or mailboxes can have the
 * same code, so all rows share one question. `null` when no model is set up.
 */
export function useAskAi(jobId: string, isSetUp: boolean): AskAi | null {
  const known = useRef(new Map<string, Promise<AiExplanation>>());
  const ask = useCallback((code: string, isNew: boolean) => {
    const last = known.current.get(code);
    if (last && !isNew) return last;
    const answer = explain(jobId, { code });
    known.current.set(code, answer);
    const forget = () => { if (known.current.get(code) === answer) known.current.delete(code); };
    answer.then(({ ok }) => { if (!ok) forget(); }, forget);
    return answer;
  }, [jobId]);
  return isSetUp ? ask : null;
}

/** A guess about a code that the catalogue does not explain. */
export const AskLocalAi = ({ ask, error }: { ask: AskAi | null; error: Explained }) =>
  ask && GENERAL.includes(error.code) && isPlain(error.detail) ? <Ask ask={ask} code={error.detail} hasAdvice={error.suggestion !== ""} /> : null;

/** `hasAdvice`: not for a job that cannot run again, where the page has no advice either. */
function Ask({ ask, code, hasAdvice }: { ask: AskAi; code: string; hasAdvice: boolean }) {
  const { run, busy, error } = useAction();
  const [answer, setAnswer] = useState<AiExplanation | null>(null);
  return (
    // Not on paper: a printed page is kept as a proof, and this is a guess.
    <div className="space-y-2 pt-1 print:hidden">
      <Button
        type="button" variant="outline" size="sm" aria-disabled={busy}
        onClick={() => {
          if (busy) return;
          setAnswer(null);
          void run(() => ask(code, answer !== null), setAnswer);
        }}
      >
        {busy ? "Asking the local AI…" : "Ask the local AI"}
      </Button>
      <div role="status" className="space-y-1 empty:hidden">
        {!answer ? null : !answer.ok ? "The model gave no usable answer." : (
          <>
            <p className="text-fg-muted">Suggestion from a local AI model. Not checked. It changes nothing.</p>
            <p>{answer.cause}</p>
            {hasAdvice ? <p>{answer.advice}</p> : null}
          </>
        )}
      </div>
      {error ? <ErrorAlert {...errorAlertProps(error)} /> : null}
    </div>
  );
}
