import { AlertTriangle, Ban, Check, Circle, Clock, type LucideIcon, Pause, Pencil, Play, Search, X } from "lucide-react";
import type { JobStatus, MailboxStatus, MigrationMode } from "../api/types";

type Status = JobStatus | MailboxStatus;

/** `bar`: the edge of its card on the dashboard. */
const MAP: Record<Status, { text: string; Icon: LucideIcon; cls: string; bar: string }> = {
  Draft: { text: "Draft", Icon: Pencil, cls: "text-idle", bar: "bg-idle" },
  PreFlight: { text: "Scanning", Icon: Search, cls: "text-accent", bar: "bg-accent" },
  AwaitingApproval: { text: "Needs your approval", Icon: AlertTriangle, cls: "text-warning", bar: "bg-warning" },
  Pending: { text: "Not started", Icon: Circle, cls: "text-idle", bar: "bg-idle" },
  Running: { text: "Copying", Icon: Play, cls: "text-accent", bar: "bg-accent" },
  Paused: { text: "Paused", Icon: Pause, cls: "text-idle", bar: "bg-idle" },
  // Such a run can have left something open. Only the results page knows, and only it says "complete".
  Completed: { text: "Finished", Icon: Check, cls: "text-success", bar: "bg-success" },
  Partial: { text: "Needs your attention", Icon: AlertTriangle, cls: "text-warning", bar: "bg-warning" },
  Failed: { text: "Failed", Icon: X, cls: "text-error", bar: "bg-error" },
  Cancelled: { text: "Cancelled", Icon: Ban, cls: "text-idle", bar: "bg-idle" },
};

/** `waiting`: for the next try. */
interface Shown { status: Status; mode?: MigrationMode; cancelling?: boolean; waiting?: boolean }

/** A server that is newer than this page can have a status that the page does not know. */
const lookFor = (status: Status) => MAP[status] ?? { ...MAP.Pending, text: status };

export const statusText = ({ status, mode, cancelling, waiting }: Shown) =>
  cancelling ? "Cancelling" : waiting ? "Waiting" : status === "Running" && mode === "reconcile" ? "Checking" : lookFor(status).text;

/** The look of what it is, or of what it will be. */
const lookOf = ({ status, cancelling, waiting }: Shown) => (waiting && !cancelling ? { ...MAP.Pending, Icon: Clock } : lookFor(cancelling ? "Cancelled" : status));

export const statusBar = (shown: Shown) => lookOf(shown).bar;

export function StatusChip(shown: Shown) {
  const { Icon, cls } = lookOf(shown);
  return (
    <span className={`inline-flex items-center gap-1.5 text-sm whitespace-nowrap ${cls}`}>
      <Icon size={14} aria-hidden />
      <span>{statusText(shown)}</span>
    </span>
  );
}
