import { useEffect } from "react";

/** The title of the browser tab. A page without one is "EMaigrator". */
export function useTitle(page: string) {
  useEffect(() => {
    document.title = `${page} - EMaigrator`;
    return () => { document.title = "EMaigrator"; };
  }, [page]);
}
