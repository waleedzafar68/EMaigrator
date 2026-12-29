import { createElement } from "react";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { ApiError, apiFetch } from "./client";

const JSON_TYPE = { "Content-Type": "application/json" };
const answers = (body: BodyInit | null, init?: ResponseInit) =>
  vi.stubGlobal("fetch", vi.fn().mockImplementation(() => Promise.resolve(new Response(body, init))));

async function refusal(work: Promise<unknown>): Promise<ApiError> {
  const error = await work.then(() => null, (e: unknown) => e);
  expect(error).toBeInstanceOf(ApiError);
  return error as ApiError;
}

describe("apiFetch", () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("calls /api/v1 with credentials include and parses JSON", async () => {
    const fetchMock = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ id: "m1", status: "Draft" }), { status: 200, headers: JSON_TYPE }),
    );
    vi.stubGlobal("fetch", fetchMock);
    const out = await apiFetch<{ id: string; status: string }>("/migrations/m1");
    expect(out.id).toBe("m1");
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/api/v1/migrations/m1");
    expect(init.credentials).toBe("include");
  });

  it("g66_the_server_text_and_fields_reach_the_user", async () => {
    const row = "Row 3: the source mailbox a@old.com is there twice.";
    const text = "The file has mistakes. Correct it, then choose it again.";
    answers(
      JSON.stringify({ code: "INVALID_CSV", message: text, traceId: "4f9c21a8", fields: { pairs: [row] } }),
      { status: 400, headers: JSON_TYPE },
    );
    const refused = await refusal(apiFetch("/migrations/m1/scope"));
    expect(refused).toMatchObject({
      status: 400, code: "INVALID_CSV", message: text, traceId: "4f9c21a8",
      fields: { pairs: [row] }, jobStatus: null, retryAfter: null,
    });
    render(createElement(ErrorAlert, errorAlertProps(refused)));
    expect(screen.getByRole("alert")).toHaveTextContent(text);
    expect(screen.getByRole("listitem").textContent).toBe(row);
    await userEvent.click(screen.getByRole("button", { name: "Technical details" }));
    expect(screen.getByRole("alert")).toHaveTextContent("4f9c21a8");

    answers("<html><h1>502 Bad Gateway</h1></html>", { status: 502, headers: { "Content-Type": "text/html" } });
    expect(await refusal(apiFetch("/migrations"))).toMatchObject({
      status: 502, code: null, message: "The server gave an answer we cannot read (502).", fields: {},
    });

    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new TypeError("Failed to fetch")));
    expect(await refusal(apiFetch("/migrations"))).toMatchObject({
      status: 0, code: null, message: "The server cannot be reached.",
    });
  });

  it("reads the job status of a 409 and the wait of a 429", async () => {
    const body = { code: "INVALID_STATE", message: "This job is Running.", traceId: "1", status: "Running" };
    answers(JSON.stringify(body), { status: 409 });
    expect(await refusal(apiFetch("/x"))).toMatchObject({ jobStatus: "Running", retryAfter: null });
    answers(JSON.stringify({ code: "RATE_LIMITED", message: "Too many tries.", traceId: "1" }), {
      status: 429, headers: { "Retry-After": "42" },
    });
    expect(await refusal(apiFetch("/x"))).toMatchObject({ jobStatus: null, retryAfter: 42 });
  });

  it.each([
    ["no body", null, 500],
    ["another shape", '{"error":"no"}', 400],
    ["a part of the shape", '{"code":"INTERNAL","traceId":"1"}', 500],
    ["a list", "[]", 400],
    ["null", "null", 400],
    ["half a body", '{"code":"INTERNAL",', 500],
    ["nothing in place of the data", "", 200],
    ["a page in place of the data", "<!doctype html>", 200],
  ])("says so when an answer cannot be read: %s", async (_, body, status) => {
    answers(body, { status, headers: { "X-Trace-Id": "77aa" } });
    expect(await refusal(apiFetch("/x"))).toMatchObject({
      status, code: null, traceId: "77aa", message: `The server gave an answer we cannot read (${status}).`,
    });
  });

  it("says that the server is away when the connection breaks inside an answer", async () => {
    const body = new ReadableStream({ start: (stream) => stream.error(new TypeError("network error")) });
    answers(body, { status: 200 });
    expect(await refusal(apiFetch("/x"))).toMatchObject({ status: 0, message: "The server cannot be reached." });
  });

  it.each([["the answer", undefined], ["its end", undefined], ["the answer", new AbortController().signal]])("ends a request that waits for %s, after the longest time of the server (signal of the caller: %s)", async (what, own) => {
    vi.useFakeTimers();
    // The fake clock does not reach the real AbortSignal.timeout.
    vi.spyOn(AbortSignal, "timeout").mockImplementation((time) => {
      const limit = new AbortController();
      setTimeout(() => limit.abort(new DOMException("too slow", "TimeoutError")), time);
      return limit.signal;
    });
    vi.stubGlobal("fetch", (_: string, { signal }: RequestInit) => {
      const silence = new Promise<never>((_, reject) => { signal?.addEventListener("abort", () => reject(signal.reason as Error)); });
      return what === "the answer" ? silence : Promise.resolve({ status: 200, text: () => silence });
    });
    const ended = vi.fn();
    void apiFetch("/x", { method: "POST", signal: own }).catch(ended);
    await vi.advanceTimersByTimeAsync(180_000);
    expect(ended).not.toHaveBeenCalled(); // the server answers a slow test after 3 minutes itself
    await vi.advanceTimersByTimeAsync(20_000);
    expect(ended.mock.calls[0]?.[0]).toMatchObject({ status: 0, message: "The server cannot be reached." });
  });

  it("also works in a browser that cannot join two signals", async () => {
    vi.stubGlobal("AbortSignal", { timeout: AbortSignal.timeout.bind(AbortSignal) });
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(new Response("{}", { status: 200 })));
    vi.stubGlobal("fetch", fetchMock);
    const { signal } = new AbortController();
    await expect(apiFetch("/x")).resolves.toEqual({});
    await expect(apiFetch("/x", { signal })).resolves.toEqual({});
    expect((fetchMock.mock.lastCall?.[1] as RequestInit).signal).toBe(signal);
  });

  it("passes an abort of the caller on as it is", async () => {
    vi.stubGlobal("fetch", vi.fn((_: string, init: RequestInit) => {
      init.signal?.throwIfAborted();
      return Promise.reject(new Error("not aborted"));
    }));
    const work = apiFetch("/x", { signal: AbortSignal.abort() });
    await expect(work).rejects.toMatchObject({ name: "AbortError" });
  });

  it("names the type of a text body, and leaves that of a form to the browser", async () => {
    const fetchMock = vi.fn().mockImplementation(() => Promise.resolve(new Response(null, { status: 204 })));
    vi.stubGlobal("fetch", fetchMock);
    const typeOf = async (body?: BodyInit) => {
      await apiFetch("/x", { method: "PUT", body });
      return new Headers(fetchMock.mock.lastCall?.[1].headers).get("Content-Type");
    };
    expect(await typeOf("{}")).toBe("application/json");
    expect(await typeOf(new FormData())).toBeNull();
    expect(await typeOf()).toBeNull();
  });

  it("never touches localStorage for auth", async () => {
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    const getItem = vi.spyOn(Storage.prototype, "getItem");
    answers("{}", { status: 200 });
    await apiFetch("/migrations");
    expect(setItem).not.toHaveBeenCalledWith(expect.stringMatching(/token|auth|jwt/i), expect.anything());
    expect(getItem).not.toHaveBeenCalledWith(expect.stringMatching(/token|auth|jwt/i));
  });
});
