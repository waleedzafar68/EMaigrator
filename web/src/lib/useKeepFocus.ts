import { type FocusEvent, type RefObject, useLayoutEffect, useRef } from "react";

/**
 * When the element with the focus goes away, the focus goes to the one with the id in its `data-heir`, or with its own id, or
 * to `top`. The result goes on the element around all of them.
 */
export function useKeepFocus(top: RefObject<HTMLElement | null>) {
  const last = useRef<HTMLElement | null>(null);
  useLayoutEffect(() => {
    const gone = last.current;
    if (gone && !gone.isConnected) (document.getElementById(gone.dataset.heir ?? gone.id) ?? top.current)?.focus();
  });
  return {
    onFocus: (event: FocusEvent<HTMLElement>) => { last.current = event.target; },
    // An element of a window in the background is still the focus of its page.
    onBlur: (event: FocusEvent<HTMLElement>) => { if (document.activeElement !== event.target) last.current = null; },
  };
}
