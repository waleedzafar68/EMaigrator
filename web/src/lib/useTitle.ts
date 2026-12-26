import { useEffect } from "react";

/** The title of the browser tab. A page inside another one has the word while it is there. */
export function useTitle(page: string | undefined) {
  useEffect(() => {
    if (!page) return;
    const before = document.title;
    document.title = `${page} - EMaigrator`;
    return () => { document.title = before; };
  }, [page]);
}
