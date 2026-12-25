import { useCallback, useRef, useState } from "react";
import { ApiError } from "../api/client";

/**
 * The work behind a button. A second click while `busy` does nothing, and a failure ends in `error`.
 * Mark the busy button with `aria-disabled`: `disabled` would take the focus away from it.
 */
export function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const running = useRef(false);

  const run = useCallback(async (work: () => Promise<void>) => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    setError(null);
    try {
      await work();
    } catch (failure) {
      if (failure instanceof ApiError) {
        setError(failure);
      } else {
        console.error(failure);
        setError(new ApiError(0, "Something went wrong. Please try again."));
      }
    } finally {
      running.current = false;
      setBusy(false);
    }
  }, []);

  const clear = useCallback(() => setError(null), []);
  return { run, busy, error, clear };
}
