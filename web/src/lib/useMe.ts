import { useCallback, useEffect, useState } from "react";
import { getMe } from "../api/auth";
import type { Me } from "../api/types";
import { useAction } from "./useAction";
import { useReturn } from "./useReturn";

/** Who is signed in; `null` until the answer is there. No `error` for a 401, because that leads to sign-in. */
export function useMe() {
  const { run, error } = useAction();
  const [me, setMe] = useState<Me | null>(null);
  useEffect(() => { void run(getMe, setMe); }, [run]);
  // Another person can have signed in in a second tab. Without an answer the name stays.
  useReturn(useCallback(() => { getMe().then(setMe, () => {}); }, []));
  return { me, error: me || error?.status === 401 ? null : error };
}
