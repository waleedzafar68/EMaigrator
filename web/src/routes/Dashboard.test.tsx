import { act, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { JobStatus, Migration, StreamEvents } from "../api/types";
import { admin, fakeServer, json, open, refusal } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMigration, aProgress } from "../test/fixtures";
import { m365, workmail } from "../test/wizard";

const LIST = "GET /migrations?limit=100";
const never = { from: "imap", to: "graph", connections: { from: workmail, to: m365 }, mailboxCount: 1 } as const;
/** With the time: several jobs can be for the same mailbox. */
const CREATED = `4 January 2027 at ${new Date("2027-01-04T09:00:00Z").toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" })}`;
const ends = { ...never, startedAt: "2027-01-04T10:00:00Z" } as const;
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
/** The groups in their order, with the jobs of each. */
const groups = () => screen.getAllByRole("heading", { level: 2 }).map((head) => [
  head.textContent, ...within(head.parentElement!).getAllByRole("link").map((link) => link.id.replace("open-", "")),
]);
const theLink = (id: string) => document.getElementById(`open-${id}`)!;
const voice = () => screen.getByRole("status").textContent;

describe("Dashboard", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); localStorage.clear(); });

  it("shows the welcome state when there are no migrations", async () => {
    const { streams } = await openDashboard(() => page([]));
    expect(await screen.findByRole("link", { name: "Start your first migration" })).toHaveAttribute("href", "/migrations/new");
    expect(screen.getByText("EMaigrator copies a mailbox from one provider to another. Your old mailbox is never changed.")).toBeInTheDocument();
    expect(streams).toHaveLength(0);
  });

  it("g60_a_failed_list_shows_an_error_with_retry", async () => {
    const text = "Something went wrong on the server. If it happens again, report it with the trace id under Technical details.";
    const broken = () => refusal(500, "INTERNAL", text);
    let answer: () => Response | Promise<Response> = broken;
    const { asked } = await openDashboard(() => answer());
    expect(await screen.findByRole("alert")).toHaveTextContent(`The list of migrations could not be loaded. ${text}`);
    expect(screen.queryByText("Start your first migration")).not.toBeInTheDocument();

    let finish: (response: Response) => void = () => {};
    answer = () => new Promise((resolve) => { finish = resolve; });
    const again = screen.getByRole("button", { name: "Try again" });
    for (let i = 0; i < 3; i++) await userEvent.click(again);
    expect(asked()).toBe(2);
    expect(again).toHaveAttribute("aria-disabled", "true");
    expect(again).toHaveTextContent("Loading…");
    await act(async () => finish(broken()));
    expect(again).toHaveAttribute("aria-disabled", "false");
    expect(again).toHaveFocus();

    answer = () => page([running]);
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("218 mailboxes")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(document.body).not.toHaveFocus();
  });

  it("api_new_8_a_job_waiting_for_approval_opens_its_review", async () => {
    const cases: [JobStatus, string, string, isFilled?: true][] = [
      ["AwaitingApproval", "Review and approve", "/review", true], ["PreFlight", "View", "/review"], ["Running", "See how far it is", "/run"],
      ["Paused", "See how far it is", "/run"], ["Draft", "Continue setup", ""], ["Completed", "See the results", "/results"],
      ["Partial", "See the results", "/results", true], ["Failed", "See the results", "/results", true], ["Cancelled", "See the results", "/results"],
    ];
    await openDashboard(() => page(cases.map(([status], i) => aMigration({ id: `m${9 - i}`, status, ...ends }))));
    await screen.findAllByRole("listitem");
    for (const layout of ["Cards view", "List view"]) {
      await userEvent.click(screen.getByRole("button", { name: layout }));
      cases.forEach(([status, name, path, isFilled], i) => {
        const link = theLink(`m${9 - i}`);
        expect(link, status).toHaveTextContent(new RegExp(`^${name}$`));
        expect(link, status).toHaveAttribute("href", `/migrations/m${9 - i}${path}`);
        expect(link, status).toHaveClass(isFilled ? "bg-primary" : "border-input");
        // Or a list of links is nine times the same.
        expect(link).toHaveAccessibleDescription(`alice@example.com WorkMail or IMAP → Microsoft 365, created ${CREATED}`);
      });
    }
  });

  it("offers no results of a job that was cancelled before its first run, and reads the start of one that ran", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const job = (change: Partial<Migration>) => aMigration({ id: "m1", ...never, status: "AwaitingApproval", ...change });
    let now = job({});
    const view = await openDashboard(() => page([now]));
    await screen.findAllByRole("listitem");
    view.status("m1", "Cancelled");
    expect(theLink("m1")).toHaveTextContent(/^View$/);
    expect(theLink("m1")).toHaveAttribute("href", "/migrations/m1/run");
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(view.asked()).toBe(1);

    now = job({ status: "Running", startedAt: ends.startedAt });
    view.status("m1", "Running"); // approved in another window
    await act(() => vi.advanceTimersByTimeAsync(5000));
    for (const press of ["Paused", "Running"] as const) view.status("m1", press); // its start is known
    await act(() => vi.advanceTimersByTimeAsync(5000));
    view.status("m1", "Cancelled");
    expect(theLink("m1")).toHaveTextContent(/^See the results$/);
    expect(view.asked()).toBe(2);
  });

  it("shows first what waits for the person, and keeps the focus on a job that changes its group", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const statuses: JobStatus[] = ["Completed", "Draft", "Paused", "Failed", "Cancelled", "Running", "Partial", "PreFlight", "AwaitingApproval"];
    const items = statuses.map((status, i) => aMigration({ id: `m${9 - i}`, ...ends, status }));
    let list = page(items);
    const view = await openDashboard(() => list);
    await screen.findAllByRole("listitem");
    expect(groups()).toEqual([
      ["Needs you (3)", "m6", "m3", "m1"], ["In progress (3)", "m7", "m4", "m2"], ["Drafts (1)", "m8"], ["Ended (2)", "m9", "m5"],
    ]);
    view.progress("m4", { cancelling: true });
    expect(groups()[1]).toEqual(["In progress (3)", "m7", "m4", "m2"]);

    act(() => theLink("m4").focus());
    view.status("m4", "Cancelled");
    expect(groups()).toEqual([
      ["Needs you (3)", "m6", "m3", "m1"], ["In progress (2)", "m7", "m2"], ["Drafts (1)", "m8"], ["Ended (3)", "m9", "m5", "m4"],
    ]);
    expect(theLink("m4")).toHaveFocus();
    act(() => theLink("m4").blur());
    view.status("m7", "Completed");
    expect(document.body).toHaveFocus(); // nothing takes the focus that did not have it

    act(() => theLink("m8").focus());
    list = page(items.filter(({ id }) => id !== "m8"), "m1"); // discarded in another window
    view.status("mb", "Draft");
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(groups().map(([name]) => name)).toEqual(["Needs you", "In progress", "Ended"]); // not all jobs are here
    expect(document.body).not.toHaveFocus();
  });

  it("says which job it is, how far it is and what it needs", async () => {
    const one = aMigration({ id: "m2", ...ends, status: "Paused", progress: aProgress({ total: 1000, migrated: 999, percent: 99.9 }) });
    await openDashboard(() => page([running, one, draft, aMigration({ id: "d0" })]));
    await screen.findByText("218 mailboxes");
    expect(within(jobs()[0]).getByText("57% done")).toBeInTheDocument();
    expect(within(jobs()[0]).getByText("1,402 messages a minute")).toBeInTheDocument();
    expect(within(jobs()[0]).getByRole("progressbar")).toHaveAttribute("aria-valuetext", "126 of 218 messages, 57% done");
    expect(within(jobs()[1]).getByText("alice@example.com")).toBeInTheDocument();
    expect(within(jobs()[1]).getByText("99%")).toBeInTheDocument();
    expect(within(jobs()[2]).getByText("No mailbox yet")).toBeInTheDocument();
    expect(within(jobs()[2]).getByText(`WorkMail or IMAP → Microsoft 365, created ${CREATED}`)).toBeInTheDocument();
    expect(within(jobs()[3]).getByText(`Providers not chosen yet, created ${CREATED}`)).toBeInTheDocument();
    expect(screen.getByText("4 migrations")).toBeInTheDocument();
    expect(voice()).toBe("Copying: 1, Paused: 1, Draft: 2.");
    // Not beside the name when there is room, and below it when there is none.
    for (const chip of [within(jobs()[0]).getByText("Copying"), within(jobs()[1]).getByText("Paused")]) {
      expect(chip.parentElement!.parentElement).not.toHaveClass("flex");
    }
  });

  it.each(["cards", "list"])("has a bar and a percentage only while a job runs: %s", async (layout) => {
    localStorage.setItem("em-dash-layout", layout);
    const ended = aProgress({ total: 3200, migrated: 3197, failed: 3 });
    const items = [
      aMigration({ id: "m4", ...ends, status: "Partial", progress: ended }),
      aMigration({ id: "m3", ...ends, status: "Partial", progress: aProgress({ migrated: 20 }) }),
      aMigration({ id: "m2", ...ends, status: "Completed", progress: aProgress({ migrated: 20 }) }),
      aMigration({ id: "m1", ...ends, status: "PreFlight", progress: aProgress({ total: 0, migrated: 0 }) }),
      aMigration({ id: "m0", ...ends, status: "Failed", progress: aProgress({ total: 0, migrated: 0 }) }),
      aMigration({ id: "l9", ...never, status: "Cancelled", progress: aProgress({ total: 0, migrated: 0 }) }),
      aMigration({ id: "l8", ...ends, status: "Paused", progress: aProgress({ total: 0, migrated: 0 }) }),
      aMigration({ id: "l7", ...ends, status: "Running", progress: aProgress({ failed: 1 }) }),
      aMigration({ id: "l6", ...ends, status: "Failed", progress: aProgress({ migrated: 20 }) }),
      aMigration({ id: "l5", ...ends, status: "Cancelled", progress: aProgress() }),
    ];
    await openDashboard(() => page(items));
    await screen.findAllByRole("listitem");
    const job = (id: string) => within(theLink(id).closest("li")!);
    for (const id of ["m4", "m3", "m2", "m1", "m0", "l9", "l6", "l5"]) {
      expect(job(id).queryByText(/%/)).not.toBeInTheDocument();
      expect(job(id).queryByRole("progressbar")).not.toBeInTheDocument();
    }
    expect(job("l7").queryAllByRole("progressbar")).toHaveLength(layout === "cards" ? 1 : 0);
    // The list says as much as the card.
    for (const [id, text] of [
      ["m4", "3,200 of 3,200 messages tried, 3 failed"], ["m3", "Some mail may be missing"], ["m0", "The run stopped before its end"], ["l9", "Not counted"],
      ["l6", "The run stopped before its end"], ["l5", "5 of 20 messages"], ["m2", "20 of 20 messages"],
      ["l8", "Not counted yet"], ["l7", "6 of 20 messages tried, 1 failed"],
    ]) expect(job(id).getByText(text), id).toBeInTheDocument();
    expect(job("m1").queryByText(/Not counted/)).not.toBeInTheDocument();
  });

  it.each(["cards", "list"])("says how a paused job goes on, only while it is paused: %s", async (layout) => {
    localStorage.setItem("em-dash-layout", layout);
    const view = await openDashboard(() => page([aMigration({ id: "r1", ...ends, status: "Paused", progress: aProgress() })]));
    await screen.findAllByRole("listitem");
    const LINE = "Nothing is copied until you press Resume.";
    expect(within(jobs()[0]).getByText(LINE)).toBeInTheDocument();
    expect(within(jobs()[0]).getByText("25%")).toBeInTheDocument();
    expect(groups()[0][0]).toBe("In progress (1)");
    view.progress("r1", { cancelling: true });
    expect(screen.queryByText(LINE)).not.toBeInTheDocument();
    view.progress("r1", { cancelling: false });
    expect(screen.getByText(LINE)).toBeInTheDocument();
    view.status("r1", "Running");
    expect(screen.queryByText(LINE)).not.toBeInTheDocument();
  });

  it("toggles cards and list, and keeps the choice", async () => {
    await openDashboard(() => page([running]));
    await screen.findByText("218 mailboxes");
    await userEvent.click(screen.getByRole("button", { name: /list view/i }));
    expect(localStorage.getItem("em-dash-layout")).toBe("list");
    expect(within(jobs()[0]).getByText("57% done")).toBeInTheDocument();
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
    expect(within(jobs()[0]).getByText(/^60%/)).toBeInTheDocument();
    progress("r1", { progress: aProgress({ migrated: 14 }), mode: "reconcile" });
    expect(within(jobs()[0]).getByText(/^70%/)).toBeInTheDocument();
    expect(within(jobs()[0]).getByText("Checking")).toBeInTheDocument();
    progress("r1", { cancelling: true });
    expect(within(jobs()[0]).getByText("Cancelling")).toBeInTheDocument();
    // A new run right after the cancelled one, both between two looks of the server.
    progress("r1", { cancelling: false });
    status("r1", "Running");
    expect(within(jobs()[0]).getByText("Copying")).toBeInTheDocument();
    const before = voice();
    status("r1", "Cancelled");
    expect(within(jobs()[1]).getByText("Cancelled")).toBeInTheDocument();
    expect(within(jobs()[1]).getByRole("link", { name: "See the results" })).toBeInTheDocument();
    expect(voice()).not.toBe(before);
    expect(voice()).toBe("Cancelled: 1, Paused: 1.");
    expect(within(jobs()[0]).getByText(/^10%/)).toBeInTheDocument();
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

  it.each([["top", true], ["end", false]])("shows more on demand, and leaves the events of older jobs alone until then: the button at the %s", async (_, isTop) => {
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

    expect(screen.getByText("The newest 2 migrations. Older ones may need you too.")).toBeInTheDocument();
    const buttons = screen.getAllByRole("button", { name: "Show older migrations" });
    expect(buttons).toHaveLength(2);
    expect(buttons[0].compareDocumentPosition(jobs()[0])).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(buttons[1].compareDocumentPosition(jobs()[1])).toBe(Node.DOCUMENT_POSITION_PRECEDING);
    await userEvent.dblClick(buttons[isTop ? 0 : 1]);
    for (const button of buttons) {
      expect(button).toHaveTextContent("Loading…");
      expect(button).toHaveAttribute("aria-disabled", "true");
    }
    expect(view.asked("GET /migrations?after=m9&limit=100")).toBe(1);
    view.status("m5", "Completed"); // told while the page is under way, and never again
    expect(groups()).toEqual([["In progress", "r1", "m9"]]);
    await act(async () => answer(page([old("m5"), old("m4")])));
    expect(groups()).toEqual([["In progress (3)", "r1", "m9", "m4"], ["Ended (1)", "m5"]]);
    expect(within(jobs()[3]).getByText("Finished")).toBeInTheDocument();
    expect(theLink("m5")).toHaveFocus(); // the newest of the new ones, though it stands last
    expect(screen.getByText("4 migrations")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Show older migrations" })).not.toBeInTheDocument();
    view.progress("m4", { progress: aProgress({ migrated: 20 }) });
    expect(within(jobs()[2]).getByText("99%")).toBeInTheDocument();
  });

  it("shows no job twice, and reads as many again as it shows", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const some = (from: number, to: number) =>
      Array.from({ length: from - to + 1 }, (_, i) => aMigration({ id: `m${from - i}`, ...ends, status: "Completed" }));
    const view = await openDashboard(() => page(some(400, 301), "m301"), {
      // m301 has come along again: a job before it was discarded in the meantime.
      "GET /migrations?after=m301&limit=100": () => page(some(301, 252), "m252"),
      "GET /migrations?limit=149": () => page(some(400, 252), "m252"),
      "GET /migrations?limit=150": () => page(some(400, 251), "m251"),
    });
    await userEvent.click((await screen.findAllByRole("button", { name: "Show older migrations" }))[0]);
    expect(jobs()).toHaveLength(149);
    expect(screen.getByText("The newest 149 migrations. Older ones may need you too.")).toBeInTheDocument();
    view.status("m999", "PreFlight");
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(view.asked("GET /migrations?limit=149")).toBe(1);
    expect(view.asked()).toBe(1);
  });

  it("keeps the older pages when the first one is read again, and drops what is gone", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const job = (id: string) => aMigration({ id, ...ends, status: "Draft" });
    let first = page([job("m9"), job("m8")], "m8");
    const { status } = await openDashboard(() => first, { "GET /migrations?after=m8&limit=100": () => page([job("m5")]) });
    await userEvent.click((await screen.findAllByRole("button", { name: "Show older migrations" }))[0]);
    expect(jobs()).toHaveLength(3);
    first = page([job("ma"), job("m8")], "m8"); // m9 was discarded
    status("ma", "Draft");
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(within(screen.getByRole("main")).getAllByRole("link", { name: "Continue setup" }).map((link) => link.getAttribute("href")))
      .toEqual(["/migrations/ma", "/migrations/m8", "/migrations/m5"]);
    expect(screen.queryByRole("button", { name: "Show older migrations" })).not.toBeInTheDocument();
  });

  it("says beside the pressed button that the next page could not be read, and keeps the list", async () => {
    await openDashboard(() => page([running], "r1"), {
      "GET /migrations?after=r1&limit=100": () => refusal(500, "INTERNAL", "Something went wrong on the server."),
    });
    const buttons = await screen.findAllByRole("button", { name: "Show older migrations" });
    for (const [i, side] of [Node.DOCUMENT_POSITION_FOLLOWING, Node.DOCUMENT_POSITION_PRECEDING].entries()) {
      await userEvent.click(buttons[i]);
      expect(screen.getByRole("alert")).toHaveTextContent("Something went wrong on the server.");
      expect(screen.getByRole("alert").compareDocumentPosition(jobs()[0])).toBe(side);
      expect(buttons[i]).toHaveFocus();
      expect(jobs()).toHaveLength(1);
    }
  });

  it("says that the connection is lost, reads the list meanwhile, and says that it is back", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let job = running;
    const { streams, send } = await openDashboard(() => page([job]));
    await screen.findByText("218 mailboxes");
    const TEXT = "This page lost its connection to EMaigrator and is trying again. The status and the numbers may be out of date.";
    act(() => streams[0].fail(FakeEventSource.CONNECTING));
    expect(screen.getByText(TEXT, { selector: ":not([role])" })).toBeInTheDocument();
    expect(voice()).toBe(TEXT);
    expect(screen.queryByText(/messages a minute/)).not.toBeInTheDocument();
    job = { ...running, status: "Completed" };
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(within(jobs()[0]).getByText("Finished")).toBeInTheDocument();
    send("snapshot", { migrations: [{ id: "r1", status: "Completed", mode: "migrate", cancelling: false, progress: aProgress() }] });
    expect(screen.queryByText(TEXT)).not.toBeInTheDocument();
    expect(voice()).toBe("The connection is back. Finished: 1.");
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
    expect(within(jobs()[0]).getByText("Needs your attention")).toBeInTheDocument();
  });
});
