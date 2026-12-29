import { useCallback, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { ApiError } from "../api/client";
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

const REGION = "w-0 min-w-[min(100%,65ch)] not-empty:mt-2";

/** `isNew`: also when an answer is known. */
export type AskAi = (code: string, isNew: boolean) => Promise<AiExplanation>;

/**
 * Asks about the codes of this job. A small computer needs long for an answer, and many folders or mailboxes can have the
 * same code, so all rows share one question and the last good answer. `null` when no model is set up.
 * `onRefused`: the server does not know the code any more, so the job is not as this page shows it.
 */
export function useAskAi(jobId: string, isSetUp: boolean, onRefused: () => void): AskAi | null {
  const good = useRef(new Map<string, AiExplanation>());
  const open = useRef(new Map<string, Promise<AiExplanation>>());
  const ask = useCallback(async (code: string, isNew: boolean) => {
    const known = good.current.get(code);
    if (known && !isNew) return known;
    const last = open.current.get(code);
    if (last) return last;
    const question = explain(jobId, { code });
    open.current.set(code, question);
    try {
      const answer = await question;
      if (answer.ok) good.current.set(code, answer);
      return answer;
    } catch (failure) {
      if (failure instanceof ApiError && failure.status === 404) onRefused();
      throw failure;
    } finally {
      open.current.delete(code);
    }
  }, [jobId, onRefused]);
  return isSetUp ? ask : null;
}

/** A guess about a code that the catalogue does not explain. */
export const AskLocalAi = ({ ask, error }: { ask: AskAi | null; error: Explained }) =>
  ask && GENERAL.includes(error.code) && isPlain(error.detail) ? <Ask ask={ask} code={error.detail} hasAdvice={error.suggestion !== ""} /> : null;

/**
 * `hasAdvice`: not for a job that cannot run again, where the page has no advice either.
 * Known limit: the folder table has a row for wide and one for narrow screens, so an answer is not seen after a phone is turned.
 */
function Ask({ ask, code, hasAdvice }: { ask: AskAi; code: string; hasAdvice: boolean }) {
  const { run, busy, error } = useAction();
  const [answer, setAnswer] = useState<AiExplanation | null>(null);
  const [answers, setAnswers] = useState(0);
  const [isUnusable, setIsUnusable] = useState(false);
  return (
    // Not on paper: a printed page is kept as a proof, and this is a guess.
    <div className="pt-1 pb-2 print:hidden">
      <Button
        type="button" variant="outline" size="sm" aria-disabled={busy} className="aria-disabled:opacity-50"
        onClick={() => {
          if (busy) return;
          setIsUnusable(false);
          void run(() => ask(code, answer !== null), (next) => {
            if (!next.ok) return setIsUnusable(true);
            setAnswer(next);
            setAnswers((count) => count + 1);
          });
        }}
      >
        {busy ? "Asking the local AI…" : answer ? "Ask again" : "Ask the local AI"}
      </Button>
      {error ? <div className="mt-2"><ErrorAlert {...errorAlertProps(error)} /></div> : null}
      {/* Both regions are there from the start: a screen reader reads what changes in them, and each as a whole. The width does not move the columns of the folder table. */}
      <div role="status" className={REGION}>
        {busy ? (
          <p className="flex items-start gap-2 text-fg-muted">
            <Loader2 size={16} aria-hidden className="mt-0.5 shrink-0 animate-spin" />
            <span>This can take up to a minute. {answer ? "A new answer replaces the one below." : "The answer appears here."} The question changes nothing in your mailboxes.</span>
          </p>
        ) : !isUnusable ? null : answer ? <p>The local AI gave no usable answer this time. This is its earlier answer:</p> : (
          <p>
            The local AI gave no usable answer. {hasAdvice ? "Follow the advice above. " : ""}
            Perhaps the local AI was still starting. Then it can help to ask again in two minutes.
          </p>
        )}
      </div>
      <div aria-live="polite" aria-atomic="true" className={REGION}>
        {answer ? (
          // The key puts the box in anew, so a screen reader also reads an answer that says the same again.
          <div key={answers} className="space-y-1 border-l-2 border-input pl-3">
            <p className="font-semibold">This is a guess by an AI model. It can be wrong.</p>
            <p>Do not delete, move or change mail because of it.{hasAdvice ? " If it differs from the advice above, follow the advice above." : ""}</p>
            <p className="pt-2 font-medium">What the error code {code} could mean:</p>
            <p>{answer.cause}</p>
            {hasAdvice ? <><p className="pt-2 font-medium">What you could try:</p><p>{answer.advice}</p></> : null}
          </div>
        ) : null}
      </div>
    </div>
  );
}
