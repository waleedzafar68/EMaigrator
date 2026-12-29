import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fakeEventSource, FakeEventSource } from "../test/fakeEventSource";
import { aProgress } from "../test/fixtures";
import { setUnauthorizedHandler } from "./client";
import { openEvents } from "./events";

const { CONNECTING, CLOSED } = FakeEventSource;
const SECOND = 1_000;
const MINUTE = 60 * SECOND;
const snapshot = { migrations: [] };

describe("openEvents", () => {
  const signIn = vi.fn();
  const fetchMock = vi.fn();
  const on = { snapshot: vi.fn(), progress: vi.fn(), status: vi.fn(), preflight: vi.fn(), link: vi.fn(), poll: vi.fn() };
  let streams: FakeEventSource[];
  let close: () => void = () => {};

  /** Every answer of `/auth/me` from now on. */
  const meAnswers = (status: number) =>
    fetchMock.mockImplementation(() => Promise.resolve(new Response("{}", { status })));
  const wait = (time: number) => vi.advanceTimersByTimeAsync(time);
  function tab(state: "hidden" | "visible") {
    vi.spyOn(document, "hidden", "get").mockReturnValue(state === "hidden");
    document.dispatchEvent(new Event("visibilitychange"));
  }

  beforeEach(() => {
    vi.useFakeTimers();
    streams = fakeEventSource();
    vi.stubGlobal("fetch", fetchMock);
    meAnswers(200);
    setUnauthorizedHandler(signIn);
  });
  afterEach(() => {
    close();
    setUnauthorizedHandler(null);
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    vi.resetAllMocks();
  });

  it("asks for all jobs, or for the named ones", () => {
    close = openEvents(null, on);
    openEvents(["a", "b&c"], on)();
    expect(streams.map((stream) => stream.url)).toEqual([
      "/api/v1/events",
      "/api/v1/events?migrationId=a&migrationId=b%26c",
    ]);
  });

  it("hands each event to its handler", () => {
    close = openEvents(null, on);
    const progress = { migrationId: "a", mode: "migrate", cancelling: false, progress: aProgress(), mailbox: null } as const;
    streams[0].send("snapshot", snapshot);
    streams[0].send("progress", progress);
    streams[0].send("status", { migrationId: "a", status: "Completed" });
    streams[0].send("preflight", { migrationId: "a", state: "done", error: null });
    expect(on.snapshot.mock.calls).toEqual([[snapshot]]);
    expect(on.progress.mock.calls).toEqual([[progress]]);
    expect(on.status.mock.calls).toEqual([[{ migrationId: "a", status: "Completed" }]]);
    expect(on.preflight.mock.calls).toEqual([[{ migrationId: "a", state: "done", error: null }]]);
    expect(on.link.mock.calls).toEqual([["live"]]);
  });

  it("polls every 10 s from a lost connection to the next snapshot", async () => {
    close = openEvents(null, on);
    streams[0].send("snapshot", snapshot);
    streams[0].fail(CONNECTING);
    expect(on.link).toHaveBeenLastCalledWith("reconnecting");
    // The browser fails again and again. That must not put off the poll.
    for (let i = 0; i < 6; i++) {
      await wait(4 * SECOND);
      streams[0].fail(CONNECTING);
    }
    expect(on.poll).toHaveBeenCalledTimes(2);
    await wait(6 * SECOND);
    expect(on.poll).toHaveBeenCalledTimes(3);

    streams[0].send("snapshot", snapshot);
    expect(on.link).toHaveBeenLastCalledWith("live");
    await wait(MINUTE);
    expect(on.poll).toHaveBeenCalledTimes(3);

    streams[0].fail(CONNECTING); // lost once more
    await wait(10 * SECOND);
    expect(on.poll).toHaveBeenCalledTimes(4);
    expect(streams).toHaveLength(1);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("goes to sign-in when a closed stream meets a 401", async () => {
    meAnswers(401);
    close = openEvents(null, on);
    streams[0].fail(CLOSED);
    expect(fetchMock.mock.calls.map(([address]) => address)).toEqual(["/api/v1/auth/me"]);
    await wait(MINUTE);
    expect(signIn).toHaveBeenCalledOnce();
    expect(streams).toHaveLength(1);
    expect(on.poll).not.toHaveBeenCalled();
  });

  it.each([200, 500])("opens a new stream 3 s after a closed one when /auth/me answers %i", async (status) => {
    meAnswers(status);
    close = openEvents(["a"], on);
    streams[0].fail(CLOSED);
    expect(on.link.mock.calls).toEqual([["reconnecting"]]);
    await wait(2_999);
    expect(streams).toHaveLength(1);
    await wait(1);
    expect(streams.map((stream) => stream.url)).toEqual([streams[0].url, streams[0].url]);
    streams[1].send("snapshot", snapshot);
    expect(on.link).toHaveBeenLastCalledWith("live");
    expect(signIn).not.toHaveBeenCalled();
  });

  // 429 when too many streams are open: the browser gives up and hides the status.
  it("polls every 10 s and tries every 3 s while the server refuses the stream", async () => {
    close = openEvents(null, on);
    for (let tries = 1; tries <= 10; tries++) {
      streams.at(-1)?.fail(CLOSED);
      await wait(3 * SECOND - 1);
      expect(streams).toHaveLength(tries);
      await wait(1);
    }
    expect(on.poll).toHaveBeenCalledTimes(3);
    streams[10].send("snapshot", snapshot);
    expect(on.link).toHaveBeenLastCalledWith("live");
  });

  it("goes on when /auth/me never answers", async () => {
    // The fake clock does not reach the real AbortSignal.timeout.
    vi.spyOn(AbortSignal, "timeout").mockImplementation((time) => {
      const limit = new AbortController();
      setTimeout(() => limit.abort(new DOMException("too slow", "TimeoutError")), time);
      return limit.signal;
    });
    fetchMock.mockImplementation((_, { signal }: RequestInit) => new Promise((_, reject) => {
      signal?.addEventListener("abort", () => reject(signal.reason as DOMException));
    }));
    close = openEvents(null, on);
    streams[0].fail(CLOSED);
    await wait(13 * SECOND - 1);
    expect(streams).toHaveLength(1);
    await wait(1);
    expect(streams).toHaveLength(2);
    streams[1].send("snapshot", snapshot);
    expect(on.link).toHaveBeenLastCalledWith("live");

    // The question of a hidden tab has the same limit.
    fetchMock.mockClear();
    tab("hidden");
    await wait(40 * SECOND + 10 * MINUTE);
    const [[, { signal }]] = fetchMock.mock.calls as [string, RequestInit][];
    expect(signal?.aborted).toBe(true);
  });

  it("asks at once when the session has ended", async () => {
    meAnswers(401);
    close = openEvents(null, on);
    streams[0].send("session-expired", {});
    await wait(0);
    expect(signIn).toHaveBeenCalledOnce();
    expect(streams[0].readyState).toBe(CLOSED);
  });

  it("takes a fresh snapshot when an event cannot be read", async () => {
    close = openEvents(null, on);
    streams[0].sendText("status", '{"migrationId":');
    expect(on.status).not.toHaveBeenCalled();
    expect(streams[0].readyState).toBe(CLOSED);
    expect(on.link).toHaveBeenLastCalledWith("reconnecting");
    await wait(3 * SECOND);
    expect(streams).toHaveLength(2);
  });

  it("is silent after close()", async () => {
    close = openEvents(null, on);
    streams[0].fail(CONNECTING);
    close();
    close();
    expect(streams[0].readyState).toBe(CLOSED);
    on.link.mockClear();
    tab("hidden");
    await wait(20 * MINUTE);
    tab("visible");
    expect(streams).toHaveLength(1);
    expect(fetchMock).not.toHaveBeenCalled();
    expect(on.poll).not.toHaveBeenCalled();
    expect(on.link).not.toHaveBeenCalled();
  });

  it("opens nothing when the page is left while /auth/me is under way, or in the 3 s after it", async () => {
    for (const later of [0, SECOND]) {
      close = openEvents(null, on);
      streams.at(-1)?.fail(CLOSED);
      if (later) await wait(later);
      close();
    }
    await wait(MINUTE);
    expect(streams).toHaveLength(2);
    expect(on.poll).not.toHaveBeenCalled();
  });

  describe("in a hidden tab", () => {
    it("closes the stream after 30 s and says nothing", async () => {
      close = openEvents(null, on);
      streams[0].send("snapshot", snapshot);
      on.link.mockClear();
      tab("hidden");
      await wait(29 * SECOND);
      expect(streams[0].readyState).not.toBe(CLOSED);
      await wait(SECOND);
      expect(streams[0].readyState).toBe(CLOSED);

      await wait(10 * MINUTE - 1);
      expect(fetchMock).not.toHaveBeenCalled();
      await wait(1);
      expect(fetchMock.mock.calls.map(([address]) => address)).toEqual(["/api/v1/auth/me"]);
      await wait(10 * MINUTE);
      expect(fetchMock).toHaveBeenCalledTimes(2);
      expect(on.link).not.toHaveBeenCalled();
      expect(on.poll).not.toHaveBeenCalled();

      on.snapshot.mockClear();
      tab("visible");
      expect(streams).toHaveLength(2);
      streams[1].send("snapshot", snapshot);
      expect(on.snapshot).toHaveBeenCalledOnce();
      await wait(20 * MINUTE);
      expect(fetchMock).toHaveBeenCalledTimes(2);
    });

    it("keeps the stream when the tab comes back in time", async () => {
      close = openEvents(null, on);
      tab("hidden");
      await wait(20 * SECOND);
      tab("visible");
      await wait(MINUTE);
      expect(streams).toHaveLength(1);
      expect(streams[0].readyState).not.toBe(CLOSED);
    });

    it("closes the stream of a page that was opened hidden", async () => {
      tab("hidden");
      close = openEvents(null, on);
      expect(streams).toHaveLength(1);
      await wait(30 * SECOND);
      expect(streams[0].readyState).toBe(CLOSED);
    });

    it("stops a poll and a new try that are under way", async () => {
      close = openEvents(null, on);
      tab("hidden");
      await wait(28 * SECOND);
      streams[0].fail(CLOSED);
      await wait(MINUTE);
      expect(streams).toHaveLength(1);
      expect(on.poll).not.toHaveBeenCalled();
    });

    it("asks nothing for a page that was left in the 30 s", async () => {
      openEvents(null, on)();
      tab("hidden");
      openEvents(null, on)();
      await wait(30 * MINUTE);
      expect(fetchMock).not.toHaveBeenCalled();
    });

    it("goes to sign-in when the session ends meanwhile, and stays closed", async () => {
      meAnswers(401);
      close = openEvents(null, on);
      tab("hidden");
      await wait(30 * SECOND + 30 * MINUTE);
      expect(signIn).toHaveBeenCalledOnce();
      tab("visible");
      expect(streams).toHaveLength(1);
    });
  });
});
