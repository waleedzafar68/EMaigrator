import { WifiOff } from "lucide-react";
import type { Link } from "../../api/events";

export const LOST = "This page lost its connection to EMaigrator and is trying again. The status and the numbers may be out of date.";

/** Silent: the `Announcer` of the page says it. */
export function ReconnectingIndicator({ state }: { state: Link }) {
  if (state !== "reconnecting") return null;
  return (
    <p className="flex items-start gap-2 rounded-[var(--radius)] border border-throttled-line bg-throttled-bg p-3 text-sm">
      <WifiOff size={16} aria-hidden className="mt-0.5 shrink-0 text-throttled" /> {LOST}
    </p>
  );
}
