import type { Explained, FolderResult, MailboxProgress, Migration, Progress, Results } from "../api/types";

/** A job as `POST /migrations` answers it. */
export function aMigration(change?: Partial<Migration>): Migration {
  return {
    id: "0193e7a0-0000-7000-8000-000000000001",
    status: "Draft",
    mode: "migrate",
    wizardStep: 1,
    from: null,
    to: null,
    isBatch: false,
    mailboxCount: 0,
    includeFolders: [],
    excludeFolders: [],
    since: null,
    before: null,
    storeSubjects: false,
    keepSecretsUntil: null,
    connections: { from: null, to: null },
    progress: null,
    error: null,
    createdAt: "2027-01-04T09:00:00Z",
    startedAt: null,
    finishedAt: null,
    dataDeletedAt: null,
    cancelling: false,
    ...change,
  };
}

export function aProgress(change?: Partial<Progress>): Progress {
  return {
    total: 20,
    migrated: 5,
    skipped: 0,
    failed: 0,
    percent: 25,
    msgPerMin: 0,
    throttled: false,
    reconcile: null,
    ...change,
  };
}

export function aMailbox(change?: Partial<MailboxProgress>): MailboxProgress {
  return {
    id: "b1", source: "a@old.com", dest: "a@new.com", status: "Running", currentFolder: null,
    total: 10, migrated: 5, skipped: 0, failed: 0, msgPerMin: 0, throttledUntil: null,
    startedAt: null, finishedAt: null, error: null, ...change,
  };
}

export function anExplained(change?: Partial<Explained>): Explained {
  return {
    code: "MESSAGE_TOO_LARGE", detail: "graph:413", diagnosis: "The message is too large.", suggestion: "Copy it by hand.", helpUrl: null, ...change,
  };
}

export function aFolder(change?: Partial<FolderResult>): FolderResult {
  return {
    mailboxId: "b1", source: ["INBOX"], dest: ["INBOX"], total: 10, migrated: 10, skipped: 0, failed: 0, toCompare: 0,
    sourceCount: 10, destFound: 10, destMissing: 0, error: null, ...change,
  };
}

/** Of a run in which all mail arrived. */
export function someResults(change?: Partial<Results>): Results {
  return {
    status: "Completed", counts: { total: 10, migrated: 10, skipped: 0, failed: 0 }, folders: [aFolder()], matched: true,
    checkedAt: "2026-12-27T10:05:00Z", failures: [], notes: [], durationSeconds: 754, logDeletesAt: "2027-03-27T10:06:00Z", aiHelp: false, ...change,
  };
}
