import { useEffect } from "react";

/** Looks again when the person comes back to this tab. */
export function useReturn(look: () => void) {
  useEffect(() => {
    const onChange = () => { if (!document.hidden) look(); };
    document.addEventListener("visibilitychange", onChange);
    return () => document.removeEventListener("visibilitychange", onChange);
  }, [look]);
}
