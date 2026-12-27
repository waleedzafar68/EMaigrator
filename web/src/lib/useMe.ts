import { useCallback, useEffect, useState } from "react";
import { getMe, onMe } from "../api/auth";
import type { ApiError } from "../api/client";
import type { Me } from "../api/types";
import { useReturn } from "./useReturn";

/** Who is signed in; `null` until the answer is there. No `error` for a 401, because that leads to sign-in. */
export function useMe() {
  const [me, setMe] = useState<Me | null>(null);
  const [error, setError] = useState<ApiError | null>(null);
  useEffect(() => {
    const end = onMe(setMe);
    getMe().catch(setError);
    return end;
  }, []);
  // Another person can have signed in in a second tab. Without an answer the name stays.
  useReturn(useCallback(() => { getMe().catch(() => {}); }, []));
  return { me, error: me || error?.status === 401 ? null : error };
}
