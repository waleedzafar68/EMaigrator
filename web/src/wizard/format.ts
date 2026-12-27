import type { Counts, Migration } from "../api/types";
import { isLive, isOpen } from "./ResumeStep";

/** "1 folder", "3,201 folders", "2 mailboxes" */
export const count = (n: number, thing: string) =>
  `${n.toLocaleString()} ${thing}${n === 1 ? "" : thing.endsWith("x") ? "es" : "s"}`;

/** "1 January 2024", the day in UTC */
export const day = (time: string) =>
  new Date(time).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric", timeZone: "UTC" });

/** The same, in the time zone of the person. */
export const localDay = (time: string) =>
  new Date(time).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" });

/** "27 December 2026 at 14:05" */
export const timeOf = (time: string) => `${localDay(time)} at ${new Date(time).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}`;

/** "A, B, C and 2 more" */
export const some = (names: string[]) => names.slice(0, 3).join(", ") + (names.length > 3 ? ` and ${(names.length - 3).toLocaleString()} more` : "");

/** What a check and repair did to messages that it did not copy. `null` when there are none. */
export function repaired({ progress }: Migration): string | null {
  const n = progress?.reconcile?.backfilled;
  if (!n) return null;
  return `${count(n, "message")} that ${n === 1 ? "was" : "were"} already there got ${n === 1 ? "its" : "their"} missing attachments.`;
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
  if (bytes >= 1024 ** 2) return `${Math.round(bytes / 1024 ** 2)} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${bytes} B`;
}

export function formatDuration(seconds: number): string {
  const mins = Math.round(seconds / 60);
  if (mins < 1) return "less than a minute";
  if (mins < 60) return `about ${count(mins, "minute")}`;
  const m = mins % 60;
  return `about ${count(Math.floor(mins / 60), "hour")}${m ? ` ${count(m, "minute")}` : ""}`;
}

/** Exact, for a run that has ended: "12 min 34 s", "1 h 0 min 5 s". */
export function formatElapsed(seconds: number): string {
  const total = Math.max(0, Math.round(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return `${h ? `${h} h ` : ""}${h || m ? `${m} min ` : ""}${s} s`;
}

/** Which job it is, in the words of the person who made it. */
export const nameOf = ({ isBatch, mailboxCount, connections: { from } }: Migration) =>
  (!isBatch && from?.settings.accountEmail) || (mailboxCount ? count(mailboxCount, "mailbox") : "No mailbox yet");

export const doneOf = ({ migrated, skipped, failed }: Counts) => migrated + skipped + failed;

/**
 * A copy goes by its messages, a check and repair by its folders. 100 percent: nothing is open any more. `percent` is null when no bar
 * is true, and `share`, the percentage in words, when there is none to show. The server counts a mailbox when its copy starts, so the
 * total of a batch grows. While a copy runs, the total is at least what the scan found.
 */
export function howFar({ status, mode, isBatch, progress }: Migration): { percent: number | null; share: string | null; text: string } | null {
  if (!progress || isOpen({ status }) || status === "PreFlight") return null; // nothing has begun
  const { reconcile, total: messages, failed } = progress;
  const [done, total, thing] = reconcile ? [reconcile.foldersDone, reconcile.folderTotal, "folder"] : [doneOf(progress), messages, "message"];
  if (total === 0 && isLive({ status })) return { percent: 0, share: null, text: status === "Paused" ? "Not counted yet" : `Counting the ${thing}s` };
  if (total === 0 && (status === "Failed" || status === "Cancelled")) return { percent: null, share: null, text: "Not counted" };
  const all = total === 0 ? 100 : Math.floor((done * 100) / total);
  const percent = Math.min(all, isLive({ status }) ? 99 : 100);
  const many = `${done.toLocaleString()} of ${count(total, thing)}`;
  const tried = failed ? (reconcile ? `${many} checked, ${count(failed, "message")} failed` : `${many} tried, ${failed.toLocaleString()} failed`) : null;
  if (status === "Partial") return { percent: null, share: null, text: tried ?? "Some mail may be missing" };
  const ofWhat = isLive({ status }) && mode === "migrate" ? "" : ` (of the ${thing}s counted so far)`;
  return { percent, share: `${percent}%${isBatch && status !== "Completed" ? ` done${ofWhat}` : ""}`, text: tried ?? many };
}

/** "About 3 minutes left", "About 2 h 5 min left". `null` when nobody can know it. */
export function timeLeft({ status, cancelling, progress }: Migration): string | null {
  const open = progress ? progress.total - doneOf(progress) : 0;
  if (status !== "Running" || cancelling || !progress?.msgPerMin || open <= 0) return null;
  const minutes = Math.ceil(open / progress.msgPerMin);
  if (minutes < 60) return `About ${count(minutes, "minute")} left`;
  return `About ${Math.floor(minutes / 60).toLocaleString()} h${minutes % 60 ? ` ${minutes % 60} min` : ""} left`;
}
