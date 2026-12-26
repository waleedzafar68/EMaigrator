import { useCallback, useEffect, useState } from "react";
import type { ApiError } from "../api/client";
import { type Link, openEvents } from "../api/events";
import { getMailboxes, getMigration } from "../api/migrations";
import type { JobStatus, MailboxProgress, Migration, PageOf, StreamEvents } from "../api/types";
import { useAction } from "../lib/useAction";
import { useReturn } from "../lib/useReturn";
import { useRows } from "../lib/useRows";
import { isLive } from "./ResumeStep";

const all = <T>(items: T[]): PageOf<T> => ({ items, nextAfter: null });

export const byStatus = (status: JobStatus): Partial<Migration> => ({ status, ...(isLive({ status }) ? {} : { cancelling: false }) });

/** A cancel is not taken back, so "not cancelling" can only be older than what the page knows. The end of the run clears it. */
export const byProgress = ({ mode, progress, cancelling }: StreamEvents["progress"]): Partial<Migration> => ({
  mode, progress, ...(cancelling ? { cancelling } : {}),
});

/** The one place that holds a job, its progress and its mailboxes. */
export function useRun(first: Migration): {
  job: Migration;
  mailboxes: MailboxProgress[];
  link: Link;
  act: (call: (id: string) => Promise<Migration>) => Promise<void>;
  busy: boolean;
  error: ApiError | null;
} {
  const { id } = first;
  const { page: jobs, read: readJob, tell: tellJob, watch, take } =
    useRows<Migration>(useCallback(async () => all([await getMigration(id)]), [id]), all([first]));
  const { page: mailboxes, error: unread, read: readMailboxes, readSoon: readMailboxesSoon, tell: tellMailbox } =
    useRows<MailboxProgress>(useCallback(async () => all(await getMailboxes(id)), [id]));
  const [link, setLink] = useState<Link>("connecting");
  const { run, busy, error, clear } = useAction();

  const look = useCallback(() => {
    void readJob();
    void readMailboxes();
  }, [readJob, readMailboxes]);
  useReturn(look);
  useEffect(() => { void readMailboxes(); }, [readMailboxes]);
  useEffect(() => { if (unread) readMailboxesSoon(); }, [unread, readMailboxesSoon]);
  useEffect(
    () => openEvents([id], {
      link: setLink,
      poll: look,
      snapshot: ({ migrations }) => {
        tellJob(migrations.map((job) => [job.id, job]));
        readMailboxesSoon(); // a snapshot does not have them
        clear(); // "cannot be reached" is no longer true
      },
      progress: (news) => {
        tellJob([[id, byProgress(news)]]);
        if (news.mailbox) tellMailbox([[news.mailbox.id, news.mailbox]]);
        else readMailboxesSoon();
      },
      status: ({ status }) => tellJob([[id, byStatus(status)]]),
    }),
    [id, look, tellJob, tellMailbox, readMailboxesSoon, clear],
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

  return { job: jobs!.items[0], mailboxes: mailboxes?.items ?? [], link, act, busy, error };
}
