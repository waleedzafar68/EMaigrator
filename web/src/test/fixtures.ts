import type { MailboxProgress, Migration, Progress } from "../api/types";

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
