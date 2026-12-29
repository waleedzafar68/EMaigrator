import { useEffect, useState } from "react";
import { useLocation, useNavigate } from "react-router-dom";

/** What stands behind `#`, for example `setup=<code>`. It leaves the address bar at once and lives only in this page. */
export function useFragment(): URLSearchParams {
  const { hash, pathname } = useLocation();
  const navigate = useNavigate();
  const [taken, setTaken] = useState(hash);
  // Another link opened in this tab changes only the fragment, so the page stays.
  if (hash && hash !== taken) setTaken(hash);
  useEffect(() => {
    if (hash) void navigate(pathname, { replace: true });
  }, [hash, pathname, navigate]);
  return new URLSearchParams(taken.slice(1));
}
