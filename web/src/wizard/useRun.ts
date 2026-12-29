import { useCallback, useEffect, useRef, useState } from "react";
import type { ApiError } from "../api/client";
import { type Link, openEvents } from "../api/events";
import { getMailboxes, getMigration } from "../api/migrations";
import type { JobStatus, MailboxProgress, Migration, PageOf, StreamEvents } from "../api/types";
import { useAction } from "../lib/useAction";
import { useReturn } from "../lib/useReturn";
import { useRows } from "../lib/useRows";
import { isLive } from "./ResumeStep";

/** Else a read on a line that stands still would keep the page waiting for minutes. */
const LIMIT = 10_000;

const all = <T>(items: T[]): PageOf<T> => ({ items, nextAfter: null });

export const byStatus = (status: JobStatus): Partial<Migration> => ({ status, ...(isLive({ status }) ? {} : { cancelling: false }) });

export const byProgress = ({ mode, progress, cancelling }: StreamEvents["progress"]): Partial<Migration> => ({ mode, progress, cancelling });

/** The one place that holds a job, its progress and its mailboxes. */
export function useRun(first: Migration): {
  job: Migration;
  mailboxes: MailboxProgress[];
  link: Link;
  act: (call: (id: string) => Promise<Migration>) => Promise<void>;
  busy: boolean;
  error: ApiError | null;
  forget: () => void;
  /** Reads the job now: it is not as this page shows it. */
  look: () => void;
  /** The records of the job are deleted, which the stream does not tell. `isNow`: by this page, so today. */
  gone: (isNow: boolean) => void;
  /** A run can have ended that this page has not seen, and the job is not read yet. */
  isDoubted: boolean;
  /** Why the job could not be read. */
  unread: ApiError | null;
} {
  const { id } = first;
  const { page: jobs, error: jobUnread, isDoubted, read: readJob, renew: renewJob, readSoon: readJobSoon, tell: tellJob, watch, take } =
    useRows<Migration>(useCallback(async () => all([await getMigration(id, AbortSignal.timeout(LIMIT))]), [id]), all([first]));
  const { page: mailboxes, error: mailboxesUnread, read: readMailboxes, readSoon: readMailboxesSoon, tell: tellMailbox } =
    useRows<MailboxProgress>(useCallback(async () => all(await getMailboxes(id)), [id]));
  const [link, setLink] = useState<Link>("connecting");
  const { run, busy, error, reached, forget } = useAction();

  const lookSoon = useCallback(() => {
    readJobSoon();
    readMailboxesSoon();
  }, [readJobSoon, readMailboxesSoon]);
  useReturn(lookSoon);
  const look = useCallback(() => {
    void readJob();
    readMailboxesSoon();
  }, [readJob, readMailboxesSoon]);
  const gone = useCallback((isNow: boolean) => {
    // Before the read, which can be slow or fail. A day that is no date: not known until the read.
    tellJob([[id, { dataDeletedAt: isNow ? new Date().toISOString() : "unknown" }]]);
    look();
  }, [id, tellJob, look]);

  const job = jobs!.items[0];
  const isRunning = isLive(job);
  const wasRunning = useRef(isRunning);
  // The stream does not tell when a new run began. The read after its first refusal would, and the page would take that for one more run.
  useEffect(() => {
    if (isRunning && !wasRunning.current) {
      void readJob();
      void readMailboxes();
    }
    wasRunning.current = isRunning;
  }, [isRunning, readJob, readMailboxes]);

  useEffect(() => { void readMailboxes(); }, [readMailboxes]);
  useEffect(() => { if (mailboxesUnread) readMailboxesSoon(); }, [mailboxesUnread, readMailboxesSoon]);
  useEffect(() => { if (jobUnread) readJobSoon(); }, [jobUnread, readJobSoon]);
  useEffect(
    () => openEvents([id], {
      link: setLink,
      poll: lookSoon,
      snapshot: ({ migrations }) => {
        tellJob(migrations.map((job) => [job.id, job]));
        renewJob(); // a snapshot does not tell that a whole run was missed, also not the first one
        readMailboxesSoon(); // it has none
        reached();
      },
      progress: (news) => {
        tellJob([[id, byProgress(news)]]);
        if (news.mailbox) tellMailbox([[news.mailbox.id, news.mailbox]]);
        else readMailboxesSoon();
      },
      status: ({ status }) => {
        tellJob([[id, byStatus(status)]]);
        if (isLive({ status })) return;
        renewJob(); // it can be the end of a run whose begin this page has not seen
        void readMailboxes(); // now, or the table shows mailboxes as copying beside "Copy finished"
      },
    }),
    [id, lookSoon, tellJob, tellMailbox, renewJob, readMailboxes, readMailboxesSoon, reached],
  );

  const act = useCallback(
    (call: (id: string) => Promise<Migration>) => run(async () => {
      try {
        return await watch(call(id).then((job) => all([job])));
      } catch (refused) {
        void readJob(); // it is not as this page shows it
        throw refused;
      }
    }, take),
    [run, watch, id, readJob, take],
  );

  return { job, mailboxes: mailboxes?.items ?? [], link, act, busy, error, forget, look, gone, isDoubted, unread: jobUnread };
}
