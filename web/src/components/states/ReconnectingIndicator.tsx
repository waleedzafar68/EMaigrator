import { WifiOff } from "lucide-react";
import type { Link } from "../../api/events";

export const LOST = "Connection lost. Showing the last known numbers.";

/** Silent: the `Announcer` of the page says it. */
export function ReconnectingIndicator({ state }: { state: Link }) {
  if (state !== "reconnecting") return null;
  return (
    <p className="flex items-start gap-2 rounded-[var(--radius)] border border-throttled-line bg-throttled-bg p-3 text-sm">
      <WifiOff size={16} aria-hidden className="mt-0.5 shrink-0 text-throttled" /> {LOST}
    </p>
  );
}
