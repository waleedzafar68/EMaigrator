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
  /** A run can have ended that this page has not seen, and the job is not read yet. */
  isDoubted: boolean;
} {
  const { id } = first;
  const { page: jobs, error: jobUnread, isDoubted, read: readJob, renew: renewJob, readSoon: readJobSoon, tell: tellJob, watch, take } =
    useRows<Migration>(useCallback(async () => all([await getMigration(id, AbortSignal.timeout(LIMIT))]), [id]), all([first]));
  const { page: mailboxes, error: unread, read: readMailboxes, readSoon: readMailboxesSoon, tell: tellMailbox } =
    useRows<MailboxProgress>(useCallback(async () => all(await getMailboxes(id)), [id]));
  const [link, setLink] = useState<Link>("connecting");
  const wasAway = useRef(false);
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
  useEffect(() => { if (unread) readMailboxesSoon(); }, [unread, readMailboxesSoon]);
  useEffect(() => { if (jobUnread) readJobSoon(); }, [jobUnread, readJobSoon]);
  useEffect(
    () => openEvents([id], {
      link: (state) => {
        setLink(state);
        if (state === "reconnecting") wasAway.current = true;
      },
      poll: lookSoon,
      snapshot: ({ migrations }) => {
        tellJob(migrations.map((job) => [job.id, job]));
        // A snapshot has no mailboxes, and does not tell that a whole run was missed.
        if (wasAway.current) renewJob();
        else void readJob();
        readMailboxesSoon();
        wasAway.current = true; // each stream has one snapshot, so before the next one the line is away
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
        readMailboxesSoon();
      },
    }),
    [id, lookSoon, tellJob, tellMailbox, readJob, renewJob, readMailboxesSoon, reached],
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

  return { job, mailboxes: mailboxes?.items ?? [], link, act, busy, error, forget, look, isDoubted };
}
