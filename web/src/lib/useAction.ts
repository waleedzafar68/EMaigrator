import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError } from "../api/client";

/**
 * The work behind a button. A second click while `busy` does nothing, and a failure ends in `error`.
 * Mark the busy button with `aria-disabled`: `disabled` would take the focus away from it.
 * Navigate in `done`, as in `run(() => createJob(), (job) => navigate(job.id))`: it is left out when the person has gone.
 * A route with a parameter needs a `key` for that, or its page stays when only the parameter changes.
 */
export function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<ApiError | null>(null);
  const running = useRef(false);
  const here = useRef(false);
  useEffect(() => {
    here.current = true;
    return () => { here.current = false; };
  }, []);

  const run = useCallback(async <T>(work: () => Promise<T>, done?: (result: T) => void) => {
    if (running.current) return;
    running.current = true;
    setBusy(true);
    setError(null);
    try {
      const result = await work();
      if (here.current) done?.(result);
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

  /** Takes back that the server cannot be reached. What it refused stays until the next try. */
  const reached = useCallback(() => setError((last) => (last?.status ? last : null)), []);
  const forget = useCallback(() => setError(null), []);
  return { run, busy, error, reached, forget };
}
