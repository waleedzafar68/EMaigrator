import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { JobStatus, Migration, StreamEvents } from "../api/types";
import { admin, fakeServer, json, open, refusal } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMigration, aProgress } from "../test/fixtures";
import { m365, workmail } from "../test/wizard";

const LIST = "GET /migrations?limit=100";
const ends = { from: "imap", to: "graph", connections: { from: workmail, to: m365 }, mailboxCount: 1 } as const;
const draft = aMigration({ id: "d1", from: "imap", to: "graph" });
const running = aMigration({
  id: "r1", ...ends, status: "Running", isBatch: true, mailboxCount: 218,
  progress: aProgress({ total: 218, migrated: 126, percent: 57.7, msgPerMin: 1402 }),
});

const page = (items: Migration[], nextAfter: string | null = null) => json(200, { items, nextAfter });

/** The dashboard, with one stream. `list` is asked anew for each read. */
async function openDashboard(list: () => Response | Promise<Response>, more: Parameters<typeof fakeServer>[0] = {}) {
  const streams = fakeEventSource();
  const calls = fakeServer({ "GET /auth/me": () => json(200, admin), [LIST]: list, ...more });
  const view = await open("/");
  const send = <K extends keyof StreamEvents>(name: K, data: StreamEvents[K]) => act(() => streams.at(-1)!.send(name, data));
  return {
    ...view, streams, send,
    asked: (call = LIST) => calls.filter(([made]) => made === call).length,
    progress: (migrationId: string, more: Partial<StreamEvents["progress"]>) =>
      send("progress", { migrationId, mode: "migrate", cancelling: false, mailbox: null, progress: aProgress(), ...more }),
    status: (migrationId: string, status: JobStatus) => send("status", { migrationId, status }),
  };
}

const jobs = () => screen.getAllByRole("listitem");
const voice = () => screen.getByRole("status").textContent;

describe("Dashboard", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); localStorage.clear(); });

  it("shows the welcome state when there are no migrations", async () => {
    const { streams } = await openDashboard(() => page([]));
    expect(await screen.findByRole("link", { name: "Start your first migration" })).toHaveAttribute("href", "/migrations/new");
    expect(streams).toHaveLength(0);
  });

  it("g60_a_failed_list_shows_an_error_with_retry", async () => {
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server. Quote the trace id when you report it.");
    await openDashboard(() => answer());
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server. Quote the trace id when you report it.");
    expect(screen.queryByText("Start your first migration")).not.toBeInTheDocument();
    answer = () => page([running]);
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("218 mailboxes")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(document.body).not.toHaveFocus();
  });

  it("api_new_8_a_job_waiting_for_approval_opens_its_review", async () => {
    const cases: [JobStatus, string, string][] = [
      ["AwaitingApproval", "Review", "/review"], ["PreFlight", "Review", "/review"], ["Running", "View", "/run"], ["Paused", "View", "/run"],
      ["Draft", "Resume", ""], ["Completed", "Results", "/results"], ["Partial", "Results", "/results"], ["Failed", "Results", "/results"],
      ["Cancelled", "Results", "/results"],
    ];
    await openDashboard(() => page(cases.map(([status], i) => aMigration({ id: `m${9 - i}`, status, ...ends }))));
    await screen.findAllByRole("listitem");
    cases.forEach(([status, name, path], i) => {
      const link = within(jobs()[i]).getByRole("link", { name });
      expect(link, status).toHaveAttribute("href", `/migrations/m${9 - i}${path}`);
      expect(link).toHaveAccessibleDescription("alice@example.com"); // or a list of links is nine times the same
    });
  });

  it("says which job it is, how far it is and what it needs", async () => {
    const one = aMigration({ id: "m2", ...ends, status: "Paused", progress: aProgress({ total: 1000, migrated: 999, percent: 99.9 }) });
    await openDashboard(() => page([running, one, draft]));
    await screen.findByText("218 mailboxes");
    expect(within(jobs()[0]).getByText("57%")).toBeInTheDocument();
    expect(within(jobs()[0]).getByText("1,402 messages a minute")).toBeInTheDocument();
    expect(within(jobs()[0]).getByRole("progressbar")).toHaveAttribute("aria-valuetext", "126 of 218 messages, 57 percent");
    expect(within(jobs()[1]).getByText("alice@example.com")).toBeInTheDocument();
    expect(within(jobs()[1]).getByText("99%")).toBeInTheDocument();
    expect(within(jobs()[2]).getByText("No mailbox yet")).toBeInTheDocument();
    expect(screen.getByText("3 migrations")).toBeInTheDocument();
    expect(voice()).toBe("Copying: 1, Paused: 1, Draft: 1.");
  });

  it("toggles cards and list, and keeps the choice", async () => {
    await openDashboard(() => page([running]));
    await screen.findByText("218 mailboxes");
    await userEvent.click(screen.getByRole("button", { name: /list view/i }));
    expect(localStorage.getItem("em-dash-layout")).toBe("list");
    expect(within(jobs()[0]).getByText("57%")).toBeInTheDocument();
  });

  it("follows every job over one stream", async () => {
    const other = aMigration({ id: "r0", ...ends, status: "Paused", mailboxCount: 3, progress: aProgress({ migrated: 2 }) });
    const { streams, send, progress, status, unmount, asked } = await openDashboard(() => page([running, other]));
    await screen.findByText("218 mailboxes");
    expect(streams.map((stream) => stream.url)).toEqual(["/api/v1/events"]);

    send("snapshot", { migrations: [
      { id: "r1", status: "Running", mode: "migrate", cancelling: false, progress: aProgress({ migrated: 12 }) },
      { id: "r0", status: "Paused", mode: "migrate", cancelling: false, progress: aProgress({ migrated: 2 }) },
    ] });
    expect(within(jobs()[0]).getByText("60%")).toBeInTheDocument();
    progress("r1", { progress: aProgress({ migrated: 14 }), mode: "reconcile" });
    expect(within(jobs()[0]).getByText("70%")).toBeInTheDocument();
    expect(within(jobs()[0]).getByText("Checking")).toBeInTheDocument();
    progress("r1", { cancelling: true });
    expect(within(jobs()[0]).getByText("Cancelling")).toBeInTheDocument();
    const before = voice();
    status("r1", "Cancelled");
    expect(within(jobs()[0]).getByText("Cancelled")).toBeInTheDocument();
    expect(within(jobs()[0]).getByRole("link", { name: "Results" })).toBeInTheDocument();
    expect(voice()).not.toBe(before);
    expect(voice()).toBe("Cancelled: 1, Paused: 1.");
    expect(within(jobs()[1]).getByText("10%")).toBeInTheDocument();
    expect(streams).toHaveLength(1);
    expect(asked()).toBe(1);

    unmount();
    expect(streams[0].readyState).toBe(FakeEventSource.CLOSED);
  });

  it("reads the list again for a job that it does not know", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let items = [running];
    const { status, asked, streams } = await openDashboard(() => page(items));
    await screen.findByText("218 mailboxes");
    items = [aMigration({ id: "r2", ...ends, status: "PreFlight" }), running];
    for (let i = 0; i < 20; i++) status("r2", "PreFlight");
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(jobs()).toHaveLength(2);
    expect(asked()).toBe(2);
    status("r2", "AwaitingApproval");
    expect(within(jobs()[0]).getByText("Needs your approval")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(asked()).toBe(2);
    expect(streams).toHaveLength(1);
  });

  it("shows more on demand, and leaves the events of older jobs alone until then", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const old = (id: string) => aMigration({ id, ...ends, status: "Running", progress: aProgress() });
    let answer: (response: Response) => void = () => {};
    const view = await openDashboard(() => page([running, old("m9")], "m9"), {
      "GET /migrations?after=m9&limit=100": () => new Promise((resolve) => { answer = resolve; }),
    });
    await screen.findByText("218 mailboxes");
    view.progress("m5", {});
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(view.asked()).toBe(1);

    await userEvent.dblClick(screen.getByRole("button", { name: "Show more" }));
    expect(view.asked("GET /migrations?after=m9&limit=100")).toBe(1);
    view.status("m5", "Completed"); // told while the page is under way, and never again
    await act(async () => answer(page([old("m5"), old("m4")])));
    expect(jobs()).toHaveLength(4);
    expect(within(jobs()[2]).getByText("Complete")).toBeInTheDocument();
    expect(within(jobs()[2]).getByRole("link", { name: "Results" })).toHaveFocus();
    expect(screen.queryByRole("button", { name: "Show more" })).not.toBeInTheDocument();
    view.progress("m4", { progress: aProgress({ migrated: 20 }) });
    expect(within(jobs()[3]).getByText("99%")).toBeInTheDocument();
  });

  it("keeps the older pages when the first one is read again, and drops what is gone", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const job = (id: string) => aMigration({ id, ...ends, status: "Draft" });
    let first = page([job("m9"), job("m8")], "m8");
    const { status } = await openDashboard(() => first, { "GET /migrations?after=m8&limit=100": () => page([job("m5")]) });
    await userEvent.click(await screen.findByRole("button", { name: "Show more" }));
    expect(jobs()).toHaveLength(3);
    first = page([job("ma"), job("m8")], "m8"); // m9 was discarded
    status("ma", "Draft");
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(within(screen.getByRole("main")).getAllByRole("link", { name: "Resume" }).map((link) => link.getAttribute("href")))
      .toEqual(["/migrations/ma", "/migrations/m8", "/migrations/m5"]);
    expect(screen.queryByRole("button", { name: "Show more" })).not.toBeInTheDocument();
  });

  it("says that the next page could not be read, and keeps the list", async () => {
    await openDashboard(() => page([running], "r1"), {
      "GET /migrations?after=r1&limit=100": () => refusal(500, "INTERNAL", "Something went wrong on the server."),
    });
    await userEvent.click(await screen.findByRole("button", { name: "Show more" }));
    expect(screen.getByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(jobs()).toHaveLength(1);
    expect(screen.getByRole("button", { name: "Show more" })).toBeInTheDocument();
  });

  it("says that the connection is lost, reads the list meanwhile, and says that it is back", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let job = running;
    const { streams, send } = await openDashboard(() => page([job]));
    await screen.findByText("218 mailboxes");
    const TEXT = "Connection lost. Showing the last known numbers.";
    act(() => streams[0].fail(FakeEventSource.CONNECTING));
    expect(screen.getByText(TEXT, { selector: ":not([role])" })).toBeInTheDocument();
    expect(voice()).toBe(TEXT);
    job = { ...running, status: "Completed" };
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(within(jobs()[0]).getByText("Complete")).toBeInTheDocument();
    send("snapshot", { migrations: [{ id: "r1", status: "Completed", mode: "migrate", cancelling: false, progress: aProgress() }] });
    expect(screen.queryByText(TEXT)).not.toBeInTheDocument();
    expect(voice()).toBe("The connection is back. Complete: 1.");
  });

  it("reads the list when a hidden tab comes back, and keeps it when that fails", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let answer = () => page([running]);
    const { asked } = await openDashboard(() => answer());
    await screen.findByText("218 mailboxes");
    const comeBack = () => act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
      await vi.advanceTimersByTimeAsync(5000);
    });
    answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await comeBack();
    expect(asked()).toBe(2);
    expect(screen.getByText("218 mailboxes")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    answer = () => page([{ ...running, status: "Partial" }]);
    await act(() => vi.advanceTimersByTimeAsync(5000)); // by itself
    expect(within(jobs()[0]).getByText("Needs your decision")).toBeInTheDocument();
  });
});
