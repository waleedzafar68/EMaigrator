import { WifiOff } from "lucide-react";
import type { Link } from "../../api/events";

export function ReconnectingIndicator({ state }: { state: Link }) {
  if (state !== "reconnecting") return null;
  return (
    <span role="status" className="inline-flex items-center gap-1.5 text-sm text-fg-muted">
      <WifiOff size={14} aria-hidden /> Reconnecting…
    </span>
  );
}
