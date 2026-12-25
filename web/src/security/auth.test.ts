import { afterEach, describe, expect, it, vi } from "vitest";
import { apiFetch } from "../api/client";
import { openEvents } from "../api/events";
import { fakeEventSource } from "../test/fakeEventSource";

describe("auth per API scheme (httpOnly cookie)", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("sends credentials include and no token-derived Authorization header", async () => {
    const fetchMock = vi.fn().mockResolvedValue(new Response("{}", { status: 200 }));
    vi.stubGlobal("fetch", fetchMock);
    await apiFetch("/migrations");
    const init = fetchMock.mock.calls[0][1];
    expect(init.credentials).toBe("include");
    const headers = (init.headers ?? {}) as Record<string, string>;
    expect(Object.keys(headers).map((k) => k.toLowerCase())).not.toContain("authorization");
  });

  it("opens the event stream with nothing but job ids in its address", () => {
    const streams = fakeEventSource();
    openEvents(["m1"], {})();
    const { pathname, searchParams } = new URL(streams[0].url, "http://localhost");
    expect(pathname).toBe("/api/v1/events");
    expect([...searchParams]).toEqual([["migrationId", "m1"]]);
  });
});
