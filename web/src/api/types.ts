// FROZEN wire contract. Replaces web/src/api/types.ts. camelCase JSON, times are ISO 8601 in UTC.
// The Rust types generate openapi.json; a test proves that the generated types and these are assignable both ways.

export type ProviderId = "imap" | "graph" | "gmail";
export type ConnectionSide = "from" | "to";
export type MigrationMode = "migrate" | "reconcile";
export type JobStatus =
  | "Draft" | "PreFlight" | "AwaitingApproval" | "Running" | "Paused"
  | "Completed" | "Partial" | "Failed" | "Cancelled";
export type MailboxStatus = "Pending" | "Running" | "Completed" | "Partial" | "Failed" | "Cancelled";
export type LedgerStatus = "Pending" | "Writing" | "Migrated" | "Skipped" | "Failed";
export type AuthMethod = "ImapBasic" | "GraphAppOAuth" | "GmailServiceAccountDwd" | "WorkMailImpersonation";
export type Severity = "Info" | "Warning" | "Blocker";
export type RemediationAction =
  | "None" | "RetryWithBackoff" | "FlattenFolder" | "SanitizeFolderName"
  | "RenameFolder" | "MergeFolder" | "SkipMessage";
export type IssueType =
  | "FolderTooDeep" | "IllegalFolderName" | "FolderPathTooLong" | "ReservedFolderName" | "FolderCollision"
  | "MessageTooLarge" | "MessageLarge" | "MissingCapability" | "SlowRun" | "ScopeNotFound" | "FolderNotRead" | "SharedDestination"
  | "HiddenFolders";
/** Folder segments, outermost first. Join with "/" for display only. */
export type FolderPath = string[];

// ---------- errors: every answer that is not 2xx ----------
export type ErrorCode =
  | "VALIDATION_FAILED" | "INVALID_JSON" | "INVALID_CSV" | "INVALID_SIDE" | "INVALID_FORMAT"
  | "UNAUTHENTICATED" | "INVALID_CREDENTIALS" | "REGISTRATION_CLOSED" | "FORBIDDEN" | "NOT_FOUND"
  | "INVALID_STATE" | "DATA_DELETED" | "CONNECTION_NOT_TESTED" | "NO_MAILBOXES" | "PLAN_CHANGED" | "UNRESOLVED_ISSUES" | "EMAIL_TAKEN" | "OWN_ACCOUNT"
  | "TOO_LARGE" | "RATE_LIMITED" | "INTERNAL";
export interface ApiErrorBody {
  code: ErrorCode;
  message: string;
  traceId: string;
  fields?: Record<string, string[]>; // only with VALIDATION_FAILED, INVALID_CSV, UNRESOLVED_ISSUES
  status?: JobStatus;                // only with INVALID_STATE
}
/** What a mail server's refusal means. `code` is a public code of the error catalogue or "UNKNOWN_ERROR". */
export interface Explained {
  code: string;
  detail: string;                    // the sanitised signature, for example "graph:403:ErrorAccessDenied"
  diagnosis: string;
  suggestion: string;
  helpUrl: string | null;
}

// ---------- people ----------
export interface RegisterRequest { code: string; email: string; password: string; organizationName?: string }
export interface LoginRequest { email: string; password: string }
export interface Me { id: string; tenantId: string; email: string; isAdmin: boolean }
export interface InviteRequest { email: string }
export interface InviteResponse { link: string; expiresAt: string }
export interface Person { id: string; email: string; isAdmin: boolean; createdAt: string }
export interface People { people: Person[] }
export interface SetAdminRequest { isAdmin: boolean }
export interface ResetRequest { email: string }
export interface ResetConfirm { code: string; password: string }

// ---------- jobs ----------
/** `canBatch`: one secret opens every mailbox. Without it a batch works too, and each pair brings its own password. */
export interface ProviderCapability {
  id: ProviderId; canBeSource: boolean; canBeDestination: boolean; canBatch: boolean; supportedAuth: AuthMethod[];
}
export interface Counts { total: number; migrated: number; skipped: number; failed: number }
export interface MailboxProgress extends Counts {
  id: string; source: string; dest: string; status: MailboxStatus;
  currentFolder: FolderPath | null; msgPerMin: number; throttledUntil: string | null;
  startedAt: string | null; finishedAt: string | null; error: Explained | null;
  hasSecret?: boolean; // a password of its own that can be used; only in the list, not in events
}
export interface ReconcileProgress { foldersDone: number; folderTotal: number; copied: number; backfilled: number; skipped: number }
/** `total`: while a mailbox of the run is not counted yet, at least the number of messages that the scan found. */
export interface Progress extends Counts {
  /** floor((migrated + skipped + failed) * 1000 / total) / 10, and 0 when total is 0. */
  percent: number; msgPerMin: number; throttled: boolean;
  reconcile: ReconcileProgress | null; // only in mode "reconcile"
}
export interface ConnectionView {
  provider: ProviderId; auth: AuthMethod; settings: Record<string, string>; // never a secret
  hasSecret: boolean; testedAt: string | null; testOk: boolean | null; testError: Explained | null;
}
export interface Migration {
  id: string; status: JobStatus; mode: MigrationMode; wizardStep: number;
  from: ProviderId | null; to: ProviderId | null; isBatch: boolean; mailboxCount: number;
  includeFolders: FolderPath[]; excludeFolders: FolderPath[]; since: string | null; before: string | null;
  storeSubjects: boolean; keepSecretsUntil: string | null;
  connections: { from: ConnectionView | null; to: ConnectionView | null };
  progress: Progress | null; error: Explained | null;
  createdAt: string; startedAt: string | null; finishedAt: string | null;
  /** The user has cancelled a run, and the mail in progress still ends. The status stays Running or Paused until then. */
  cancelling: boolean;
  dataDeletedAt: string | null; // not null: no re-run, no reconcile
}
export interface SetEndpointsRequest { from: ProviderId; to: ProviderId }
export interface SetModeRequest { mode: MigrationMode }
/** Keys of `settings`: preset ("workmail" | "custom"), region, host, port, security, tenantId, clientId, accountEmail. */
export interface ConnectionRequest { auth: AuthMethod; settings: Record<string, string>; secret?: string }
/** `messageCount` null: not all was counted in time. The page then says "at least" before `folderCount`. */
export interface ConnectionTestResult { ok: boolean; folderCount: number; messageCount: number | null; error: Explained | null }
export interface MailboxPair { sourceMailbox: string; destMailbox: string; sourceSecret?: string }
export interface ScopeRequest {
  isBatch: boolean; pairs: MailboxPair[];
  includeFolders?: FolderPath[]; excludeFolders?: FolderPath[]; since?: string | null; before?: string | null;
  storeSubjects?: boolean; keepSecretsUntil?: string | null;
  /** `connections.from` as the page showed it when the passwords were typed. Needed with a `sourceSecret`. */
  sourceConnection?: { auth: AuthMethod; settings: Record<string, string> };
}

// ---------- pre-flight ----------
export interface PreflightIssue {
  id: string; issueType: IssueType; severity: Severity; mailboxId: string; path: FolderPath; count: number | null;
  recommendedAction: RemediationAction; options: RemediationAction[]; description: string;
}
export interface Estimate { mailboxCount: number; folderCount: number; messageCount: number; totalBytes: number; estimatedDurationSeconds: number }
export interface PreflightPlan { scanning: boolean; scanNo: number; issues: PreflightIssue[]; estimate: Estimate }
/** `scanNo` of the plan that the page shows, or 409 PLAN_CHANGED. One entry for every issue whose `options` is not empty, or 409 UNRESOLVED_ISSUES. */
export interface ApproveRequest { scanNo: number; resolutions: { issueId: string; action: RemediationAction; newName?: string }[] }

// ---------- results ----------
export interface FolderResult extends Counts {
  mailboxId: string; source: FolderPath; dest: FolderPath;
  toCompare: number; // of `failed`: the copy is there or may be there, and a person has to compare
  sourceCount: number | null; destFound: number | null; destMissing: number | null; // null until verified
  error: Explained | null; // the source refused to list this folder, so its mail is not copied
}
export interface Results {
  status: JobStatus; counts: Counts; folders: FolderResult[];
  /** null until every folder is verified. Show a tick only for true. */
  matched: boolean | null;
  /** The oldest moment at which a folder was compared in this run. Mail that came later is not in the answer. Null when no folder was compared. */
  checkedAt: string | null;
  failures: { error: Explained; count: number }[];
  notes: { error: Explained; count: number }[]; // arrived, with a change worth knowing
  durationSeconds: number | null; logDeletesAt: string | null;
  aiHelp: boolean; // true when [ai] is set
}
/** `detail` of an Explained whose code is "UNKNOWN_ERROR" or one of the three general refusals:
 *  "GRAPH_REQUEST_REFUSED", "GMAIL_REQUEST_REFUSED", "IMAP_COMMAND_REFUSED". */
export interface ExplainRequest { code: string }
export interface AiExplanation { ok: boolean; cause: string | null; advice: string | null; model: string } // ok false: no usable answer
export interface AuditEntry {
  id: string; mailboxId: string; subject: string | null; messageId: string | null; date: string | null;
  sourceFolder: FolderPath; destFolder: FolderPath; status: LedgerStatus; sizeBytes: number | null; error: Explained | null;
}
/** Lists: `?after=<nextAfter>&limit=<1..500>`. */
export interface PageOf<T> { items: T[]; nextAfter: string | null }

// ---------- GET /api/v1/events ----------
export interface StreamEvents {
  snapshot: { migrations: { id: string; status: JobStatus; mode: MigrationMode; cancelling: boolean; progress: Progress }[] };
  progress: { migrationId: string; mode: MigrationMode; cancelling: boolean; progress: Progress; mailbox: MailboxProgress | null };
  status: { migrationId: string; status: JobStatus };
  preflight: { migrationId: string; state: "done" | "failed"; error: Explained | null };
  "session-expired": Record<string, never>;
}
