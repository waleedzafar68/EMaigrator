import { getMe } from "./auth";
import { ApiError } from "./client";
import type { StreamEvents } from "./types";

/** "connecting" is where a page starts. The first snapshot makes it "live". */
export type Link = "connecting" | "live" | "reconnecting";

export interface Handlers {
  snapshot?(data: StreamEvents["snapshot"]): void;
  progress?(data: StreamEvents["progress"]): void;
  status?(data: StreamEvents["status"]): void;
  preflight?(data: StreamEvents["preflight"]): void;
  link?(state: Link): void;
  /** Every 10 s while the connection is lost. */
  poll?(): void;
}

const POLL = 10_000;
const NEXT_TRY = 3_000;
const HIDDEN = 30_000;
const KEEP_SESSION = 10 * 60_000;
const ANSWER = 10_000;

type Timer = ReturnType<typeof setTimeout>;

/** Follows the named jobs. `null` follows all jobs, and so does an empty list. Returns "close". */
export function openEvents(ids: string[] | null, on: Handlers): () => void {
  const query = new URLSearchParams((ids ?? []).map((id) => ["migrationId", id])).toString();
  const address = `/api/v1/events${query && `?${query}`}`;
  let source: EventSource | null = null;
  let polling: Timer | undefined;
  let nextTry: Timer | undefined;
  let hiding: Timer | undefined;
  let keeping: Timer | undefined;

  function open() {
    const mine = new EventSource(address);
    source = mine;
    const listen = <K extends keyof StreamEvents>(name: K, take: (data: StreamEvents[K]) => void) =>
      mine.addEventListener(name, (event: MessageEvent<string>) => {
        let data: StreamEvents[K];
        try {
          data = JSON.parse(event.data) as StreamEvents[K];
        } catch {
          return reopen(mine); // what it said is lost, and a new stream starts with all of it
        }
        take(data);
      });
    listen("snapshot", (data) => {
      stopPolling();
      on.link?.("live");
      on.snapshot?.(data);
    });
    listen("progress", (data) => on.progress?.(data));
    listen("status", (data) => on.status?.(data));
    listen("preflight", (data) => on.preflight?.(data));
    listen("session-expired", () => reopen(mine));
    mine.addEventListener("error", () => {
      if (mine.readyState === EventSource.CLOSED) reopen(mine);
      else lost(); // the browser tries again by itself
    });
  }

  function lost() {
    on.link?.("reconnecting");
    polling ??= setInterval(() => on.poll?.(), POLL);
  }

  /** An EventSource hides the status of its answer, so `/auth/me` tells whether the session is over. */
  function reopen(mine: EventSource) {
    mine.close();
    lost();
    void keepSession().then(() => {
      // Not when the page was left, or the tab hidden, in the meantime.
      if (source === mine) nextTry = setTimeout(open, NEXT_TRY);
    });
  }

  /** Asking keeps the session alive, and tells `onMe` who has it. On a 401 the client goes to sign-in, and nothing is left to do here. */
  async function keepSession() {
    try {
      // With a limit: the next try waits for the answer, and a dead connection never gives one.
      await getMe(AbortSignal.timeout(ANSWER));
    } catch (error) {
      if (error instanceof ApiError && error.status === 401) close();
    }
  }

  function stopPolling() {
    clearInterval(polling);
    polling = undefined;
  }

  function stop() {
    source?.close();
    source = null;
    stopPolling();
    clearTimeout(nextTry);
    clearInterval(keeping);
  }

  // A browser opens at most 6 connections to one host for all tabs together, so a hidden tab gives its own back.
  function look() {
    clearTimeout(hiding);
    if (document.hidden) {
      hiding = setTimeout(() => {
        stop();
        keeping = setInterval(() => void keepSession(), KEEP_SESSION);
      }, HIDDEN);
    } else if (!source) {
      clearInterval(keeping);
      open();
    }
  }

  function close() {
    document.removeEventListener("visibilitychange", look);
    clearTimeout(hiding);
    stop();
  }

  document.addEventListener("visibilitychange", look);
  open();
  look();
  return close;
}
