import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { JobStatus, MailboxProgress, Migration, Progress, StreamEvents } from "../api/types";
import { json, refusal } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMailbox, aMigration, anExplained, aProgress } from "../test/fixtures";
import { authFailed, openStep, ready } from "../test/wizard";

const { id } = aMigration();
const running: Partial<Migration> = { ...ready, status: "Running", startedAt: "2027-01-04T10:00:00Z", progress: aProgress() };
const batch: Partial<Migration> = { ...running, isBatch: true, mailboxCount: 2 };
const repairing: Partial<Migration> = {
  ...running, mode: "reconcile",
  progress: aProgress({
    total: 4000, migrated: 318, skipped: 2852, failed: 1,
    reconcile: { foldersDone: 649, folderTotal: 650, copied: 318, backfilled: 12, skipped: 2840 },
  }),
};
const a = aMailbox();
const b = aMailbox({ id: "b2", source: "b@old.com", dest: "b@new.com", migrated: 0 });

type Answers = Parameters<typeof openStep>[2];

/** The run page, with one stream. */
async function openRun(job: Partial<Migration> = running, answers: Answers = {}, boxes: MailboxProgress[] = [a]) {
  const streams = fakeEventSource();
  const page = await openStep("run", job, { "GET /mailboxes": () => json(200, boxes), ...answers });
  await screen.findByRole("table");
  const send = <K extends keyof StreamEvents>(name: K, data: StreamEvents[K]) => act(() => streams.at(-1)!.send(name, data));
  return {
    ...page,
    streams,
    status: (status: JobStatus) => send("status", { migrationId: id, status }),
    progress: (progress: Progress, more: Partial<StreamEvents["progress"]> = {}) =>
      send("progress", { migrationId: id, mode: "migrate", cancelling: false, mailbox: null, progress, ...more }),
    snapshot: (more: Partial<StreamEvents["snapshot"]["migrations"][0]> = {}) =>
      send("snapshot", { migrations: [{ id, status: "Running", mode: "migrate", cancelling: false, progress: aProgress(), ...more }] }),
  };
}

const button = (name: string | RegExp) => screen.queryByRole("button", { name });
const press = (name: string | RegExp) => userEvent.click(screen.getByRole("button", { name }));
const follow = (name: string) => userEvent.click(screen.getByRole("link", { name }));
/** By the source. Below it stands where the mailbox goes. */
const row = (address: string) => screen.getAllByRole("rowheader").find((head) => head.firstElementChild!.textContent === address)!.closest("tr")!;
const heading = () => screen.getByRole("heading", { level: 2 });
/** The state of the job, which stands beside the heading. */
const chip = (text: string) => within(heading().parentElement!).queryByText(text);
const tiles = () => Object.fromEntries(screen.getAllByRole("term").map((term) => [term.textContent, term.nextElementSibling!.textContent]));
/** The text of the smallest element that has it, also when a link is in it. */
const says = (text: string) => screen.queryAllByText((_, element) => element?.textContent === text && !element.matches("[role=status]")).length > 0;
const QUESTION = "Cancel this run? Mail already copied stays. The rest is not copied.";
const LOST = "This page lost its connection to EMaigrator and is trying again. The status and the numbers may be out of date.";
const FINISHING = "Messages being copied now are finished first. Then the run stops.";

/** An answer that comes when the test says so. */
function later() {
  let finish: (response: Response) => void = () => {};
  return {
    answer: () => new Promise<Response>((resolve) => { finish = resolve; }),
    finish: (job: Partial<Migration>) => act(async () => finish(json(200, aMigration({ ...running, ...job })))),
  };
}

function hide(hidden: boolean) {
  vi.spyOn(document, "hidden", "get").mockReturnValue(hidden);
  return act(async () => document.dispatchEvent(new Event("visibilitychange")));
}

describe("StepRun", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); sessionStorage.clear(); });

  it("api_new_10_counts_show_before_the_first_event", async () => {
    await openRun();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "25");
    expect(screen.getByText("5 of 20 messages")).toBeInTheDocument();
    expect(screen.getByText("25%")).toBeInTheDocument();
  });

  it("g44_the_time_left_is_shown", async () => {
    const page = await openRun({ ...running, progress: aProgress({ msgPerMin: 5 }) });
    expect(screen.getByText("About 3 minutes left")).toBeInTheDocument();
    page.progress(aProgress({ msgPerMin: 0 }));
    expect(screen.queryByText(/left$/)).not.toBeInTheDocument();
    expect(page.container).not.toHaveTextContent(/Infinity|NaN/);
    page.progress(aProgress({ msgPerMin: 5 }));
    expect(screen.getByText("About 3 minutes left")).toBeInTheDocument();
    page.status("Paused");
    expect(screen.queryByText(/left$/)).not.toBeInTheDocument();
  });

  it("says that the total still grows while mailboxes of a batch are not counted", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const waiting = { ...b, status: "Pending" as const, total: 0 };
    const done = { ...a, status: "Completed" as const, migrated: 10 };
    const page = await openRun({ ...batch, progress: aProgress({ total: 10, migrated: 9, msgPerMin: 5 }) }, {}, [done, waiting]);
    const note = /^1 of 2 mailboxes is not counted yet\./;
    expect(screen.getByText(note)).toBeInTheDocument();
    expect(screen.getByText("1 of 2 mailboxes finished")).toBeInTheDocument();
    expect(screen.getByText("90% done")).toBeInTheDocument();
    expect(screen.queryByText("90%")).not.toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Copying your mail. 1 of 2 mailboxes finished.");
    expect(row("b@old.com")).toHaveTextContent("Not counted yet");
    expect(screen.queryByText(/left$/)).not.toBeInTheDocument();
    page.progress(aProgress({ msgPerMin: 5 }), { mailbox: { ...b, status: "Running" } });
    expect(screen.queryByText(note)).not.toBeInTheDocument();
    expect(screen.getByText("25%")).toBeInTheDocument();
    expect(screen.getByText("About 3 minutes left")).toBeInTheDocument();
    // All that was counted is copied, but one mailbox never was.
    page.progress(aProgress({ migrated: 20 }), { mailbox: { ...waiting, status: "Cancelled" } });
    page.status("Cancelled");
    expect(screen.queryByText(note)).not.toBeInTheDocument();
    expect(screen.queryByText("100%")).not.toBeInTheDocument();
    expect(screen.getByText("1 of 2 mailboxes finished")).toBeInTheDocument();
  });

  it("counts with the plan while mailboxes of a batch are not counted", async () => {
    const waiting = { ...b, status: "Pending" as const, total: 0 };
    const page = await openRun({ ...batch, progress: aProgress({ total: 100, migrated: 10, msgPerMin: 30 }) }, {}, [{ ...a, status: "Completed", migrated: 10 }, waiting]);
    expect(screen.getByText("10%")).toBeInTheDocument();
    expect(screen.getByText("10 of 100 messages")).toBeInTheDocument();
    expect(screen.getByText("About 3 minutes left")).toBeInTheDocument();
    expect(page.container).not.toHaveTextContent(/not counted yet\.|counted so far/);
    expect(row("b@old.com")).toHaveTextContent("Not counted yet");
  });

  it("g58_the_run_screen_lists_every_mailbox", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let boxes = [a, b];
    const page = await openRun(batch, { "GET /mailboxes": () => json(200, boxes) });
    expect(screen.getAllByRole("rowheader")).toHaveLength(2);
    expect(row("a@old.com")).toHaveTextContent("5 of 10");
    expect(row("b@old.com")).toHaveTextContent("0 of 10");
    expect(screen.getByText("5 of 20 messages")).toBeInTheDocument();

    page.progress(aProgress({ migrated: 6 }), { mailbox: { ...b, migrated: 1, currentFolder: ["Archive", "<b>2023</b>"] } });
    expect(row("b@old.com")).toHaveTextContent("1 of 10");
    expect(row("b@old.com")).toHaveTextContent("Archive › <b>2023</b>");
    expect(row("a@old.com")).toHaveTextContent("5 of 10");
    expect(screen.getByText("6 of 20 messages")).toBeInTheDocument();

    boxes = [{ ...a, migrated: 7 }, { ...b, migrated: 2 }];
    page.progress(aProgress({ migrated: 9 }), { mailbox: null });
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(row("a@old.com")).toHaveTextContent("7 of 10");
    expect(row("b@old.com")).toHaveTextContent("2 of 10");
  });

  it("reads the mailboxes at most once in 5 s, and once more after the last event", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const page = await openRun();
    const before = page.asked("GET /mailboxes");
    for (let i = 0; i < 40; i++) {
      page.progress(aProgress({ msgPerMin: i }));
      await act(() => vi.advanceTimersByTimeAsync(500));
    }
    const during = page.asked("GET /mailboxes") - before;
    expect(during).toBeGreaterThanOrEqual(3);
    expect(during).toBeLessThanOrEqual(5);
    page.progress(aProgress({ migrated: 20 }));
    const last = page.asked("GET /mailboxes");
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(page.asked("GET /mailboxes")).toBeGreaterThan(last);
    const end = page.asked("GET /mailboxes");
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(page.asked("GET /mailboxes")).toBe(end);
  });

  it("keeps a row that an event changed while an older answer was under way, and drops an answer that was overtaken", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const answers: ((response: Response) => void)[] = [];
    let isSlow = false;
    const page = await openRun(running, {
      "GET /mailboxes": () => (isSlow ? new Promise((resolve) => { answers.push(resolve); }) : json(200, [a, b])),
    });
    isSlow = true;
    page.progress(aProgress());
    await act(() => vi.advanceTimersByTimeAsync(5000));
    page.progress(aProgress());
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(answers).toHaveLength(2);
    page.progress(aProgress(), { mailbox: { ...b, migrated: 4 } });
    await act(async () => answers[1](json(200, [{ ...a, migrated: 8 }, { ...b, migrated: 3 }])));
    expect(row("a@old.com")).toHaveTextContent("8 of 10");
    expect(row("b@old.com")).toHaveTextContent("4 of 10");
    await act(async () => answers[0](json(200, [{ ...a, migrated: 6 }, { ...b, migrated: 1 }])));
    expect(row("a@old.com")).toHaveTextContent("8 of 10");
    expect(row("b@old.com")).toHaveTextContent("4 of 10");
  });

  it("asks again for mailboxes that could not be read", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    fakeEventSource();
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await openStep("run", running, { "GET /mailboxes": () => answer() });
    expect(screen.getByText("The mailboxes are not here yet. This page goes on asking.")).toBeInTheDocument();
    answer = () => json(200, [a]);
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(row("a@old.com")).toHaveTextContent("5 of 10");
  });

  it("f8_a_failed_mailbox_shows_its_reason", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(2027, 0, 4, 14, 0) });
    const waits = { ...b, throttledUntil: new Date(2027, 0, 4, 14, 5).toISOString() };
    await openRun(running, {}, [{ ...a, status: "Failed", failed: 5, error: authFailed }, waits]);
    const failed = within(row("a@old.com"));
    expect(failed.getByText("Failed")).toBeInTheDocument();
    expect(failed.getByText(`${authFailed.diagnosis} ${authFailed.suggestion}`)).toBeInTheDocument();
    expect(failed.getByRole("link", { name: /^Read the guide/ })).toHaveAttribute("href", authFailed.helpUrl);
    expect(row("b@old.com")).toHaveTextContent("Waiting for the mail server until 14:05");
    expect(row("b@old.com")).not.toHaveTextContent(authFailed.diagnosis);
    // The time has come, and nothing else was told.
    await act(() => vi.advanceTimersByTimeAsync(5 * 60_000));
    expect(row("b@old.com")).not.toHaveTextContent("Waiting for");
  });

  it("says why a mailbox waits, and when the next try is", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(2027, 0, 4, 14, 0) });
    const away = { ...authFailed, code: "KEY_SERVICE_FAILED", detail: "engine:key-service", diagnosis: "The key was not available.", suggestion: "Look at the log." };
    const page = await openRun(running, {}, [{ ...a, throttledUntil: new Date(2027, 0, 4, 14, 5).toISOString(), error: away }]);
    expect(row("a@old.com")).toHaveTextContent("The key was not available. The program tries again by itself. Next try: 14:05. Look at the log.");
    const state = (text: string) => within(row("a@old.com")).queryByText(text);
    expect(state("Waiting")).toBeInTheDocument();
    expect(state("Copying")).not.toBeInTheDocument(); // one state at a time
    expect(row("a@old.com")).not.toHaveTextContent("Waiting for the mail server");
    expect(within(row("a@old.com")).getByRole("link", { name: /^Read the guide/ })).toBeInTheDocument();
    page.status("Paused");
    expect(row("a@old.com")).not.toHaveTextContent("The key was not available.");
    expect(state("Paused")).toBeInTheDocument();
    page.status("Running");
    // The next try begins, and nothing else was told.
    await act(() => vi.advanceTimersByTimeAsync(5 * 60_000));
    expect(row("a@old.com")).not.toHaveTextContent(/Next try|The key was not available/);
    expect(state("Copying")).toBeInTheDocument();
  });

  it.each<[string, Partial<Migration>, string]>([
    ["a copy", running, "Copying"],
    ["a check and repair", repairing, "The work"],
  ])("says until when one mailbox waits: %s", async (_, job, what) => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(2027, 0, 4, 14, 0) });
    const waits = (...time: [number, number, number, number, number]) => ({ ...a, throttledUntil: new Date(...time).toISOString() });
    const slow = { ...job.progress!, throttled: true };
    const page = await openRun({ ...job, progress: slow }, {}, [waits(2027, 0, 4, 14, 5)]);
    const text = (time: string) => `The mail server asked us to slow down. The program tries again at ${time}. You do not need to do anything.`;
    expect(says(text("14:05"))).toBe(true);
    expect(screen.queryByText(/continues by itself/)).not.toBeInTheDocument();
    page.progress(slow, { mode: job.mode ?? "migrate", mailbox: waits(2027, 0, 5, 9, 30) });
    expect(says(text("5 January, 09:30"))).toBe(true);
    page.progress(slow, { mode: job.mode ?? "migrate", mailbox: waits(2027, 0, 4, 14, 10) });
    expect(says(text("14:10"))).toBe(true);
    // The time has come, and nothing else was told.
    await act(() => vi.advanceTimersByTimeAsync(10 * 60_000));
    expect(screen.queryByText(/tries again at/)).not.toBeInTheDocument();
    expect(says(`The mail server asked us to slow down. ${what} continues by itself. You do not need to do anything.`)).toBe(true);
    page.progress(slow, { mode: job.mode ?? "migrate", mailbox: waits(2027, 0, 4, 14, 20) });
    expect(says(text("14:20"))).toBe(true);
  });

  it.each<[string, Partial<Migration>, string]>([
    ["one mailbox", running, "The mail server asked us to slow down. The program tries again at 14:05. You do not need to do anything."],
    ["a batch", batch, "The mail server asked us to slow down for some mailboxes. Copying continues by itself. You do not need to do anything."],
    ["a check and repair", repairing, "The mail server asked us to slow down. The program tries again at 14:05. You do not need to do anything."],
  ])("says above the buttons that the mail server is slow, only while the work goes on: %s", async (_, job, text) => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(2027, 0, 4, 14, 0) });
    const until = new Date(2027, 0, 4, 14, 5).toISOString();
    const page = await openRun({ ...job, progress: { ...job.progress!, throttled: true } }, {}, [{ ...a, throttledUntil: until }]);
    const slow = { mode: job.mode ?? "migrate" };
    expect(screen.getByText(text).compareDocumentPosition(button("Pause")!)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(row("a@old.com")).toHaveTextContent("Waiting for the mail server");
    const isSilent = () => {
      expect(screen.queryByText(/slow down/)).not.toBeInTheDocument();
      expect(row("a@old.com")).not.toHaveTextContent("Waiting for the mail server");
    };
    page.status("Paused"); // the worker has not let go yet
    isSilent();
    page.status("Running");
    expect(screen.getByText(text)).toBeInTheDocument();
    page.progress({ ...job.progress!, throttled: true }, { ...slow, cancelling: true });
    isSilent();
    page.progress(job.progress!, slow);
    expect(screen.queryByText(/slow down/)).not.toBeInTheDocument();
  });

  it("names the day of a wait that ends on another day, and shows a second wait in the same row", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(2026, 11, 27, 23, 0) });
    const wait = (...time: [number, number, number, number, number]) => ({ ...a, throttledUntil: new Date(...time).toISOString() });
    const page = await openRun(running, {}, [wait(2026, 11, 28, 14, 5)]);
    expect(row("a@old.com")).toHaveTextContent("Waiting for the mail server until 28 December, 14:05");
    page.progress(aProgress(), { mailbox: wait(2026, 11, 27, 23, 5) });
    expect(row("a@old.com")).toHaveTextContent(/until 23:05/);
    await act(() => vi.advanceTimersByTimeAsync(5 * 60_000));
    expect(row("a@old.com")).not.toHaveTextContent("Waiting for");
    page.progress(aProgress(), { mailbox: wait(2026, 11, 27, 23, 10) });
    expect(row("a@old.com")).toHaveTextContent(/until 23:10/);
  });

  it("shows a failed mailbox of a batch at the top, with the way to its row", async () => {
    const bad = (box: MailboxProgress) => ({ ...box, status: "Failed" as const, error: authFailed });
    const page = await openRun({ ...batch, mailboxCount: 3 }, {}, [a, b, bad({ ...a, id: "b3", source: "farid@old.com" })]);
    const rows = () => screen.getAllByRole("rowheader").map((head) => head.firstElementChild!.textContent);
    expect(rows()).toEqual(["farid@old.com", "a@old.com", "b@old.com"]);
    expect(says("1 mailbox failed: farid@old.com. The other mailboxes go on. You can correct it when this run has ended.")).toBe(true);
    await follow("farid@old.com");
    expect(row("farid@old.com")).toHaveFocus();
    expect(page.step()).toBe("run");

    page.progress(aProgress(), { mailbox: bad(b) });
    expect(rows()).toEqual(["b@old.com", "farid@old.com", "a@old.com"]);
    expect(says("2 mailboxes failed. The other mailboxes go on. You can correct them when this run has ended.")).toBe(true);
    await follow("2 mailboxes");
    expect(row("b@old.com")).toHaveFocus();
    page.status("Paused");
    expect(says("2 mailboxes failed. You can correct them when this run has ended.")).toBe(true);
    page.status("Running");
    page.progress(aProgress(), { mailbox: { ...a, status: "Completed" } });
    expect(says("2 mailboxes failed. You can correct them when this run has ended.")).toBe(true);
    page.status("Failed");
    expect(screen.queryByText(/You can correct/)).not.toBeInTheDocument();
  });

  it("says why a run has failed: one reason once, or where each stands", async () => {
    const bad = (box: MailboxProgress, error = authFailed) => ({ ...box, status: "Failed" as const, error });
    const page = await openRun({ ...batch, status: "Failed" }, {}, [bad(a), bad(b, { ...authFailed, code: "IMAP_LOGIN_LIMIT" })]);
    const reason = screen.getByRole("alert");
    expect(reason).toHaveTextContent(authFailed.diagnosis);
    expect(reason).toHaveTextContent(authFailed.suggestion);
    expect(within(reason).getByRole("link", { name: /^Read the guide/ })).toHaveAttribute("href", authFailed.helpUrl);
    expect(reason.compareDocumentPosition(screen.getByRole("link", { name: "See the results" }))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.getByText("The mail that was copied stays. Correct the problem first, then run it again from the results. Mail that is already there is not copied twice.")).toBeInTheDocument();
    page.unmount();

    const other = { ...authFailed, code: "IMAP_UNREACHABLE", diagnosis: "The mail server did not answer." };
    await openRun({ ...batch, status: "Failed" }, {}, [bad(a), bad(b, other)]);
    expect(says("The mailboxes failed for different reasons. The table shows the reason for each.")).toBe(true);
    await follow("The table");
    expect(row("a@old.com")).toHaveFocus();
  });

  it("has a table for a phone, with the numbers under the status", async () => {
    await openRun(running, {}, [
      { ...a, migrated: 1809, total: 3200, failed: 3, currentFolder: ["Inbox"] }, { ...b, status: "Pending", total: 0 },
      { ...b, id: "b3", source: "c@old.com", status: "Failed", total: 0 },
    ]);
    const heads = screen.getAllByRole("columnheader");
    expect(heads.map((head) => [head.textContent, head.classList.contains("max-sm:hidden")])).toEqual([
      ["Mailbox", false], ["Status", false], ["Messages", true], ["Failed messages", true],
    ]);
    const cells = within(row("a@old.com")).getAllByRole("cell");
    expect(cells.map((cell) => cell.classList.contains("max-sm:hidden"))).toEqual([false, true, true]);
    expect(within(cells[0]).getByText("Inbox").closest("p")).not.toHaveClass("max-sm:hidden");
    expect(cells[1]).toHaveClass("whitespace-nowrap");
    expect(within(cells[0]).getByText("1,812 of 3,200 messages")).toHaveClass("sm:hidden");
    expect(within(cells[0]).getByText("3 failed")).toHaveClass("sm:hidden");
    const open = within(row("b@old.com")).getAllByRole("cell")[0];
    expect(open).toHaveTextContent("Not counted yet");
    expect(open).not.toHaveTextContent("failed");
    for (const cell of within(row("c@old.com")).getAllByRole("cell").slice(0, 2)) expect(cell).toHaveTextContent(/Not counted$/);
    expect(row("c@old.com")).not.toHaveTextContent("0 of 0");
  });

  it("names the folder below the status while a mailbox is in one, and breaks an address before its @", async () => {
    const page = await openRun(running, {}, [a, b]);
    const [source, dest] = within(row("a@old.com")).getByRole("rowheader").children;
    expect([source.textContent, dest.textContent]).toEqual(["a@old.com", "to a@new.com"]);
    expect([...source.childNodes].map((node) => node.nodeName === "WBR" ? "WBR" : node.textContent)).toEqual(["a", "WBR", "@old.com"]);
    expect([...dest.childNodes].map((node) => node.nodeName === "WBR" ? "WBR" : node.textContent)).toEqual(["to ", "a", "WBR", "@new.com"]);
    expect(screen.queryByText(/^Folder: /)).not.toBeInTheDocument();
    page.progress(aProgress(), { mailbox: { ...a, currentFolder: ["Inbox", "2024"] } });
    expect(row("a@old.com")).toHaveTextContent("Folder: Inbox › 2024");
    expect(row("b@old.com")).not.toHaveTextContent("Folder:");
  });

  it("says at the top of a batch how many mailboxes have failed messages", async () => {
    const partial = (box: MailboxProgress, failed = 1) => ({ ...box, status: "Partial" as const, failed });
    const page = await openRun(batch, {}, [partial(a), b]);
    expect(says("1 mailbox has messages that failed: a@old.com.")).toBe(true);
    page.progress(aProgress(), { mailbox: partial(b) });
    expect(says("2 mailboxes have messages that failed.")).toBe(true);
    await follow("2 mailboxes");
    expect(row("a@old.com")).toHaveFocus();
    page.status("Partial");
    expect(says("2 mailboxes have messages that failed.")).toBe(false);
  });

  it("does not count with a plan in a check and repair, which has none", async () => {
    await openRun({ ...repairing, isBatch: true, mailboxCount: 2 }, {}, [{ ...a, status: "Completed" }, { ...b, status: "Pending", total: 0 }]);
    expect(screen.getByText(/^1 of 2 mailboxes is not counted yet\./)).toBeInTheDocument();
    expect(screen.getByText("1 of 2 mailboxes finished")).toBeInTheDocument();
  });

  it("g59_a_finished_run_links_to_its_results", async () => {
    const ends: [JobStatus, string, string][] = [
      ["Completed", "finished", "Open the results and compare the number of messages in each folder before you stop using the old mailbox."],
      ["Partial", "ended: some mail may be missing", "Keep the old mailbox for now. The results show what is missing and why. There you can run it again."],
      ["Failed", "failed", "The mail that was copied stays. Correct the problem first, then run it again from the results. Mail that is already there is not copied twice."],
      ["Cancelled", "cancelled", "The mail that was copied stays. The rest was not copied, so keep the old mailbox. You can run it again from the results."],
    ];
    for (const [status, end, next] of ends) {
      for (const [job, what] of [[running, "Copy"], [repairing, "Check and repair"]] as const) {
        const page = await openRun(job);
        page.status(status);
        expect(heading()).toHaveTextContent(new RegExp(`^${what} ${end}$`));
        expect(screen.getByText(next)).toBeInTheDocument();
        expect(screen.getByRole("link", { name: "See the results" })).toHaveAttribute("href", `/migrations/${id}/results`);
        expect(button(/Pause|Resume|Cancel/)).not.toBeInTheDocument();
        expect(screen.queryByText(/You can close this page/)).not.toBeInTheDocument();
        page.unmount();
      }
    }
  });

  it.each<[JobStatus, Partial<Migration>, string]>([
    ["Partial", {}, "Keep the old mailbox for now. "],
    ["Failed", {}, "The mail that was copied stays. "],
    ["Failed", { progress: aProgress({ migrated: 0 }) }, "Nothing was copied in this run. "],
    ["Cancelled", {}, "The mail that was copied stays. The rest was not copied, so keep the old mailbox. "],
  ])("does not offer another run when the data was deleted: %s, %o", async (status, job, first) => {
    const page = await openRun({ ...running, ...job, status, dataDeletedAt: "2027-04-04T10:00:00Z" });
    const text = `${first}The records of this migration were deleted, so it cannot run again. Create a new migration to copy the rest.`;
    expect(screen.getByText(text)).toBeInTheDocument();
    expect(page.container).not.toHaveTextContent(/run it again/);
  });

  it("does not send anybody to numbers that were deleted", async () => {
    await openRun({ ...running, status: "Completed", dataDeletedAt: "2027-04-04T10:00:00Z" });
    expect(screen.getByText("The records of this migration were deleted, so the results no longer show the numbers of each folder.")).toBeInTheDocument();
  });

  it("does not say that mail was not copied when the cancel came too late", async () => {
    const ended = { ...a, status: "Completed" as const };
    const late = "Every mailbox had ended when the cancel arrived.";
    const page = await openRun({ ...running, status: "Cancelled" }, {}, [ended]);
    expect(screen.getByText(`${late} The results show whether everything is there.`)).toBeInTheDocument();
    expect(page.container).not.toHaveTextContent(/was not copied/);
    page.unmount();
    const deleted = await openRun({ ...running, status: "Cancelled", dataDeletedAt: "2027-04-04T10:00:00Z" }, {}, [ended]);
    expect(screen.getByText(late)).toBeInTheDocument();
    deleted.unmount();
    await openRun({ ...running, status: "Cancelled" }, {}, [ended, { ...b, status: "Cancelled" }]);
    expect(says(late)).toBe(false);
    expect(screen.getByText(/The rest was not copied, so keep the old mailbox\./)).toBeInTheDocument();
    cleanup();
    fakeEventSource();
    await openStep("run", { ...running, status: "Cancelled" }, { "GET /mailboxes": () => new Promise(() => {}) });
    expect(await screen.findByText(/The rest was not copied, so keep the old mailbox\./)).toBeInTheDocument();
    expect(says(late)).toBe(false);
  });

  it.each(["Completed", "Partial"] as const)("gives no advice of a new run after the records were deleted: %s", async (status) => {
    // The words of crates/core/src/catalog.rs
    const error = anExplained({ code: "SOURCE_CHANGED", detail: "engine:source-changed", diagnosis: "The old mailbox changed after this run had read its list of messages.", suggestion: "Run it again to copy the new mail." });
    await openRun({ ...running, status, dataDeletedAt: "2027-03-27T12:00:00Z" }, {}, [{ ...a, status, error }]);
    expect(screen.getByRole("region", { name: "Mailboxes" })).toHaveTextContent(error.diagnosis);
    expect(document.querySelector("main")).not.toHaveTextContent("Run it again");
  });

  it("gives none either above the table of failed mailboxes", async () => {
    const error = anExplained({ code: "IMAP_AUTH_FAILED", diagnosis: "The sign-in was refused.", suggestion: "Run it again with the right password.", helpUrl: "https://example.com/guide" });
    const boxes = [a, b].map((box) => ({ ...box, status: "Failed" as const, error }));
    await openRun({ ...running, status: "Partial", isBatch: true, mailboxCount: 2, dataDeletedAt: "2027-03-27T12:00:00Z" }, {}, boxes);
    expect(screen.getByRole("link", { name: /^Read the guide for the failed mailboxes/ })).toBeInTheDocument();
    expect(document.querySelector("main")).not.toHaveTextContent(/Run it again|All failed mailboxes/);
  });

  it("says that nothing was copied by a run that never began", async () => {
    await openRun({ ...running, status: "Cancelled", startedAt: null, progress: aProgress({ total: 0, migrated: 0 }) });
    expect(screen.getByText("Nothing was copied. To copy this mail, start a new migration.")).toBeInTheDocument();
    expect(screen.queryByText(/that was copied stays/)).not.toBeInTheDocument();
    // There the records can be deleted, also of a job that never ran.
    expect(screen.getByRole("link", { name: "See the results" })).toHaveAttribute("href", `/migrations/${id}/results`);
  });

  it.each<[string, Partial<Migration>, isThere: boolean]>([
    ["nothing", { progress: aProgress({ migrated: 0, failed: 20 }) }, false],
    ["mail of the run before", { progress: aProgress({ migrated: 0, skipped: 5 }) }, true],
    ["attachments", { mode: "reconcile", progress: aProgress({
      migrated: 0, reconcile: { foldersDone: 1, folderTotal: 2, copied: 0, backfilled: 3, skipped: 0 },
    }) }, true],
  ])("says of a failed run whether mail was copied: %s", async (_, job, isThere) => {
    await openRun({ ...running, ...job, status: "Failed" });
    expect(screen.queryAllByText("The mail that was copied stays. Correct the problem first, then run it again from the results. Mail that is already there is not copied twice.")).toHaveLength(isThere ? 1 : 0);
    expect(screen.queryAllByText("Nothing was copied in this run. Correct the problem first, then run it again from the results."))
      .toHaveLength(isThere ? 0 : 1);
  });

  it.each<[JobStatus, Partial<Migration>]>([["Failed", running], ["Cancelled", running], ["Failed", repairing]])(
    "says that nothing was counted, without a percentage and a bar: %s", async (status, job) => {
      const none = aProgress({ total: 0, migrated: 0 });
      const reconcile = job.mode && { foldersDone: 0, folderTotal: 0, copied: 0, backfilled: 0, skipped: 0 };
      const page = await openRun({ ...job, status, progress: { ...none, reconcile: reconcile ?? null } }, {}, [{ ...a, status: "Completed" }]);
      expect(screen.getAllByText("Not counted")).toHaveLength(1);
      expect(page.container).not.toHaveTextContent(/\d%|0 of 0/);
      expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
    },
  );

  it.each<[string, JobStatus, Progress, string, string]>([
    ["nothing counted yet", "Running", aProgress({ total: 0, migrated: 0 }), "0", "Counting the messages"],
    ["paused before the first count", "Paused", aProgress({ total: 0, migrated: 0 }), "0", "Not counted yet"],
    ["an empty mailbox", "Completed", aProgress({ total: 0, migrated: 0 }), "100", "0 of 0 messages"],
    ["one message", "Completed", aProgress({ total: 1, migrated: 1 }), "100", "1 of 1 message"],
    ["one of a thousand is open", "Running", aProgress({ total: 1000, migrated: 990, skipped: 8, failed: 1 }), "99", "999 of 1,000 messages tried, 1 failed"],
    ["all that is known is done, but the run goes on", "Running", aProgress({ migrated: 20 }), "99", "20 of 20 messages"],
    ["more than a million", "Cancelled", aProgress({ total: 1234567, migrated: 1234566 }), "99", "1,234,566 of 1,234,567 messages"],
  ])("shows 100 percent only when nothing is open: %s", async (_, status, progress, percent, text) => {
    await openRun({ ...running, status, progress }, {}, [{ ...a, status: "Completed" }]);
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", percent);
    expect(screen.getByText(`${percent}%`)).toBeInTheDocument();
    expect(screen.getByText(text)).toBeInTheDocument();
  });

  it.each<[string, Partial<Migration>, string]>([
    ["failures", { progress: aProgress({ total: 3200, migrated: 3197, failed: 3 }) }, "3,200 of 3,200 messages tried, 3 failed"],
    ["a folder that could not be checked", { progress: aProgress({ migrated: 20 }) }, "Some mail may be missing"],
    ["failures of a repair", { mode: "reconcile", progress: { ...repairing.progress!, reconcile: { ...repairing.progress!.reconcile!, foldersDone: 650 } } },
      "650 of 650 folders checked, 1 message failed"],
  ])("never says 100 percent when some mail may be missing: %s", async (_, job, text) => {
    const page = await openRun({ ...running, ...job, status: "Partial" });
    expect(screen.getAllByText(text)).toHaveLength(1);
    expect(screen.queryAllByText("3,171 of 4,000 messages")).toHaveLength(job.mode ? 1 : 0);
    expect(page.container).not.toHaveTextContent("100%");
    expect(screen.queryByRole("progressbar")).not.toBeInTheDocument(); // a full one looks like "all done"
  });

  it("shows what was copied, was there already and failed", async () => {
    await openRun({ ...running, progress: aProgress({ total: 5000, migrated: 1200, skipped: 34, failed: 5, msgPerMin: 1402 }) });
    expect(tiles()).toEqual({ Copied: "1,200", "Already there": "34", "Failed messages": "5", "Messages a minute": "1,402" });
    expect(screen.getByText("1,239 of 5,000 messages tried, 5 failed")).toBeInTheDocument();
  });

  it("says that the rate is being measured in the first minute of a run, not 0", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date("2027-01-04T10:00:20Z") });
    const page = await openRun({ ...running, progress: aProgress({ migrated: 14 }) });
    const rate = () => tiles()["Messages a minute"];
    expect(rate()).toBe("Measuring…");
    page.progress(aProgress({ migrated: 14, msgPerMin: 30 }));
    expect(rate()).toBe("30");
    page.progress(aProgress({ migrated: 14 }));
    page.status("Paused");
    expect(rate()).toBe("0");
    page.status("Running");
    expect(rate()).toBe("Measuring…");
    await act(() => vi.advanceTimersByTimeAsync(40_000));
    expect(rate()).toBe("0");
  });

  it("follows a check and repair by its folders", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date("2027-01-04T11:00:00Z") });
    const page = await openRun(repairing);
    expect(heading()).toHaveTextContent("Checking and repairing your mail");
    expect(chip("Checking")).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "99");
    expect(screen.getByText("649 of 650 folders checked, 1 message failed")).toBeInTheDocument();
    expect(screen.getByText("3,171 of 4,000 messages")).toBeInTheDocument();
    expect(tiles()).toEqual({
      Copied: "318", "Already there": "2,852", "Failed messages": "1", "Messages a minute": "0",
    });
    // As on the results page: a repaired message was already there, so it is in that number.
    expect(says("12 messages that were already there got their missing attachments.")).toBe(true);
    expect(page.container).not.toHaveTextContent(/reconcil|backfill|throughput|migrat(e|ing)\b/i);
  });

  it("api_new_3_the_answer_to_pause_shows_at_once", async () => {
    let pause = () => refusal(409, "INVALID_STATE", "This is not possible at this point of the migration.");
    const page = await openRun(running, {
      "POST /pause": (save) => (pause ? pause() : save({ status: "Paused" })),
      "POST /resume": (save) => save({ status: "Running" }),
      "POST /cancel": (save) => save({ cancelling: true }),
    });
    await press("Pause");
    expect(await screen.findByRole("alert")).toHaveTextContent("This is not possible at this point of the migration.");
    expect(chip("Copying")).toBeInTheDocument();
    expect(button("Pause")).toBeInTheDocument();

    pause = undefined!;
    await press("Pause");
    expect(chip("Paused")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await press("Resume");
    expect(chip("Copying")).toBeInTheDocument();

    await press("Cancel");
    expect(page.sent().map(([call]) => call)).not.toContain("POST /cancel");
    await press("Yes, cancel");
    for (let isAgain = false; ; isAgain = true) {
      expect(screen.getByText(FINISHING, { selector: ":not([role])" })).toBeInTheDocument();
      expect(screen.getByText("You can close this page. The run stops by itself.")).toBeInTheDocument();
      expect(chip("Cancelling")).toBeInTheDocument();
      expect(button(/Pause|Resume|cancel/i)).not.toBeInTheDocument();
      if (isAgain) break;
      await page.reload();
      await screen.findByRole("table");
    }
  });

  it("shows a cancel of a second person without a reload", async () => {
    const page = await openRun();
    page.progress(aProgress(), { cancelling: true });
    expect(heading()).toHaveTextContent("Copy is being cancelled");
    expect(chip("Cancelling")).toBeInTheDocument();
    expect(button(/Pause|Cancel/)).not.toBeInTheDocument();
    page.status("Running"); // told after each press, also after one that was before the cancel
    expect(chip("Cancelling")).toBeInTheDocument();
    page.status("Cancelled");
    expect(chip("Cancelled")).toBeInTheDocument();
    // A new run is not cancelled.
    page.progress(aProgress({ migrated: 0 }));
    page.status("Running");
    expect(chip("Copying")).toBeInTheDocument();
  });

  it("shows the buttons of a new run that began right after a cancelled one", async () => {
    const page = await openRun({ ...running, cancelling: true });
    expect(chip("Cancelling")).toBeInTheDocument();
    // Both between two looks of the server, so the end is never told.
    page.progress(aProgress({ migrated: 0 }));
    page.status("Running");
    expect(chip("Copying")).toBeInTheDocument();
    expect(button("Pause")).toBeInTheDocument();
    expect(button("Cancel")).toBeInTheDocument();
  });

  it.each<[string, Partial<Migration>, string, string]>([
    ["a copy", running, "Copying", "You can close this page. Copying continues without it."],
    ["a check and repair", repairing, "Checking", "You can close this page. The check continues without it."],
  ])("says of a job and of its rows what they do, and whether the page can be closed: %s", async (_, job, doing, note) => {
    const page = await openRun(job, {}, [a, { ...b, status: "Completed" }]);
    const isSo = (now: string, text: string) => {
      expect(chip(now)).toBeInTheDocument();
      expect(within(row("a@old.com")).getByText(now)).toBeInTheDocument();
      expect(within(row("b@old.com")).getByText("Finished")).toBeInTheDocument();
      expect(screen.getAllByText(/You can close this page/).map((line) => line.textContent)).toEqual([text]);
    };
    isSo(doing, note);
    // Nobody knows then whether it continues.
    act(() => page.streams[0].fail(FakeEventSource.CONNECTING));
    isSo(doing, "You can close this page. Closing it does not stop the run.");
    page.status("Paused");
    isSo("Paused", "Nothing more is copied until you press Resume. You can close this page.");
    page.snapshot({ mode: job.mode ?? "migrate" });
    isSo(doing, note);
    expect(button("Cancel")!.compareDocumentPosition(screen.getByText(note))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    page.status("Paused");
    isSo("Paused", "Nothing more is copied until you press Resume. You can close this page.");
    page.progress(job.progress!, { mode: job.mode ?? "migrate", cancelling: true });
    isSo("Cancelling", "You can close this page. The run stops by itself.");
  });

  it("does not let a late answer replace what an event told during the call", async () => {
    const pause = later();
    const page = await openRun(running, { "POST /pause": pause.answer });
    await press("Pause");
    page.progress(aProgress({ migrated: 11 }));
    page.status("Paused");
    page.status("Running"); // a second person has resumed
    await pause.finish({ status: "Paused", progress: aProgress({ migrated: 6 }) });
    expect(chip("Copying")).toBeInTheDocument();
    expect(screen.getByText("11 of 20 messages")).toBeInTheDocument();
    expect(button("Pause")).toHaveAttribute("aria-disabled", "false");

    await press("Pause");
    page.progress(aProgress({ migrated: 12 }));
    await pause.finish({ status: "Paused", progress: aProgress({ migrated: 11 }) });
    expect(chip("Paused")).toBeInTheDocument();
    expect(screen.getByText("12 of 20 messages")).toBeInTheDocument();
  });

  it("does not let a read that began before a press replace its answer", async () => {
    const read = later();
    let isSlow = false;
    const page = await openRun(running, {
      "GET ": () => (isSlow ? read.answer() : json(200, aMigration(running))),
      "POST /pause": (save) => save({ status: "Paused" }),
    });
    isSlow = true;
    await hide(false);
    expect(page.asked("GET ")).toBe(2);
    await press("Pause");
    await read.finish({ status: "Running" });
    expect(chip("Paused")).toBeInTheDocument();
  });

  it("reads the job again after a refusal, and shows how it is now", async () => {
    let refused = false;
    await openRun(running, {
      "GET ": () => json(200, aMigration({ ...running, status: refused ? "Completed" : "Running" })),
      "POST /pause": () => {
        refused = true;
        return refusal(409, "INVALID_STATE", "This is not possible at this point of the migration.");
      },
    });
    await press("Pause");
    await waitFor(() => expect(heading()).toHaveTextContent("Copy finished"));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument(); // the page shows why
    expect(heading()).toHaveFocus();
  });

  it("drops a refusal when its run ends, also one that comes after the end, and does not show it over a new run", async () => {
    let refuse: () => void = () => {};
    let status: JobStatus = "Running";
    const page = await openRun(running, {
      "GET ": () => json(200, aMigration({ ...running, status })), // read again after each refusal
      "POST /pause": () => new Promise((resolve) => {
        refuse = () => resolve(refusal(409, "INVALID_STATE", "This is not possible at this point of the migration."));
      }),
    });
    await press("Pause");
    await act(async () => refuse());
    expect(screen.getByRole("alert")).toHaveTextContent("This is not possible at this point of the migration.");
    page.status("Completed");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    page.status("Running");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await press("Pause");
    page.status((status = "Completed"));
    await act(async () => refuse());
    expect(heading()).toHaveTextContent("Copy finished");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    page.status("Running");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("closes the question and drops a refusal when a new run began while the tab was hidden", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let job = running;
    const page = await openRun(running, {
      "GET ": () => json(200, aMigration(job)),
      "POST /pause": () => refusal(409, "INVALID_STATE", "This is not possible at this point of the migration."),
    });
    await press("Pause");
    await press("Cancel");
    expect(button("Yes, cancel")).toHaveClass("bg-destructive");
    expect(screen.getByRole("alert")).toBeInTheDocument();
    const away = async () => {
      await hide(true);
      await act(() => vi.advanceTimersByTimeAsync(3_600_000));
      await hide(false);
      page.snapshot();
    };
    await away();
    expect(button("Yes, cancel")).toBeInTheDocument(); // the same run
    expect(screen.getByRole("alert")).toBeInTheDocument();
    job = { ...running, startedAt: "2027-01-04T11:00:00Z" };
    await away();
    expect(button("Yes, cancel")).not.toBeInTheDocument();
    expect(button("Pause")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("keeps the first refusal in a new run that began while the page was open", async () => {
    let job: Partial<Migration> = { ...running, status: "Completed" };
    const page = await openRun(job, {
      "GET ": () => json(200, aMigration(job)),
      "POST /pause": () => refusal(409, "INVALID_STATE", "This is not possible at this point of the migration."),
    });
    const [before, boxes] = [page.asked("GET "), page.asked("GET /mailboxes")];
    job = { ...running, startedAt: "2027-01-04T11:00:00Z" };
    page.status("Running");
    await waitFor(() => expect(page.asked("GET ")).toBe(before + 1)); // the stream does not tell when it began
    expect(page.asked("GET /mailboxes")).toBe(boxes + 1);
    await press("Pause");
    expect(await screen.findByRole("alert")).toHaveTextContent("This is not possible at this point of the migration.");
    await waitFor(() => expect(page.asked("GET ")).toBe(before + 2)); // after the refusal
    expect(screen.getByRole("alert")).toBeInTheDocument();
  });

  it("takes back that the server cannot be reached when the connection is back", async () => {
    const page = await openRun(running, { "POST /pause": () => { throw new TypeError("Failed to fetch"); } });
    await press("Pause");
    expect(await screen.findByRole("alert")).toHaveTextContent("The server cannot be reached.");
    page.snapshot();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await press("Pause");
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    page.status("Completed");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("keeps a refusal until the next press, also when the connection comes back", async () => {
    const page = await openRun(running, { "POST /pause": () => refusal(409, "INVALID_STATE", "This is not possible at this point of the migration.") });
    await press("Pause");
    await screen.findByRole("alert");
    page.snapshot();
    expect(screen.getByRole("alert")).toHaveTextContent("This is not possible at this point of the migration.");
  });

  it("api_new_3_an_old_browser_cache_changes_nothing", async () => {
    sessionStorage.setItem(`em-run:${id}`, JSON.stringify({ status: "Completed", progress: aProgress({ migrated: 20, percent: 100 }), activity: [] }));
    await openRun();
    expect(chip("Copying")).toBeInTheDocument();
    expect(button("Pause")).toBeInTheDocument();
    expect(button("Cancel")).toBeInTheDocument();
    expect(screen.getByText("5 of 20 messages")).toBeInTheDocument();
  });

  it("g65_a_lost_stream_is_shown_and_heals", async () => {
    vi.stubGlobal("ResizeObserver", class { observe() {} unobserve() {} disconnect() {} }); // for the chart
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let migrated = 5;
    const page = await openRun(running, {
      "GET ": () => json(200, aMigration({ ...running, progress: aProgress({ migrated, msgPerMin: 5 }) })),
      "GET /mailboxes": () => json(200, [{ ...a, migrated }]),
    });
    const notice = () => screen.queryByText(LOST, { selector: ":not([role])" });
    page.snapshot({ progress: aProgress({ msgPerMin: 5 }) });
    expect(notice()).not.toBeInTheDocument();
    expect(screen.getByText(/left$/)).toBeInTheDocument();
    expect(tiles()).toHaveProperty("Messages a minute");
    page.progress(aProgress({ msgPerMin: 5 }));
    expect(await screen.findByRole("figure")).toBeInTheDocument(); // the rate over time
    act(() => page.streams[0].fail(FakeEventSource.CONNECTING));
    expect(notice()).toBeInTheDocument();
    expect(screen.getByText("5 of 20 messages")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(6000)); // the read that the snapshot has planned is over
    migrated = 9;
    await act(() => vi.advanceTimersByTimeAsync(4000));
    expect(screen.getByText("9 of 20 messages")).toBeInTheDocument();
    expect(row("a@old.com")).toHaveTextContent("9 of 10");
    expect(notice()).toBeInTheDocument();
    expect(screen.queryByText(/left$/)).not.toBeInTheDocument();
    expect(screen.queryByText("Messages a minute")).not.toBeInTheDocument();
    expect(screen.queryByRole("figure")).not.toBeInTheDocument();
    page.snapshot({ progress: aProgress({ migrated: 12 }) });
    expect(screen.getByText("12 of 20 messages")).toBeInTheDocument();
    expect(notice()).not.toBeInTheDocument();
    expect(page.streams).toHaveLength(1);
  });

  it("reads the job and its mailboxes when a hidden tab comes back", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let job = running;
    let boxes = [a];
    const page = await openRun(running, {
      "GET ": () => json(200, aMigration(job)), "GET /mailboxes": () => json(200, boxes),
    });
    page.snapshot();
    await hide(true);
    await act(() => vi.advanceTimersByTimeAsync(60_000));
    expect(page.streams[0].readyState).toBe(FakeEventSource.CLOSED);
    const before = page.asked("GET ");
    job = { ...running, status: "Completed", progress: aProgress({ migrated: 20, percent: 100 }) };
    boxes = [{ ...a, status: "Completed", migrated: 10 }];
    await hide(false);
    expect(page.asked("GET ")).toBe(before + 1);
    expect(heading()).toHaveTextContent("Copy finished");
    expect(row("a@old.com")).toHaveTextContent("10 of 10");
    expect(page.streams).toHaveLength(2);
  });

  it("reads nothing when the tab is hidden, and at most once in 5 s however often it comes back", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const page = await openRun();
    await act(() => vi.advanceTimersByTimeAsync(6000));
    const asked = () => [page.asked("GET "), page.asked("GET /mailboxes")];
    const [job, boxes] = asked();
    await hide(true);
    expect(asked()).toEqual([job, boxes]);
    for (let i = 0; i < 10; i++) await hide(false);
    expect(asked()).toEqual([job + 1, boxes + 1]);
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(asked()).toEqual([job + 2, boxes + 2]);
  });

  it("reads the mailboxes after a snapshot, which does not have them", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let boxes = [a];
    const page = await openRun(running, { "GET /mailboxes": () => json(200, boxes) });
    boxes = [{ ...a, migrated: 9 }];
    page.snapshot();
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(row("a@old.com")).toHaveTextContent("9 of 10");
  });

  it("reads the mailboxes when the run ends, which only the status tells", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let boxes = [a];
    const page = await openRun(running, { "GET /mailboxes": () => json(200, boxes) });
    page.progress(aProgress()); // a read just now, and the next one would wait 5 s
    await act(() => vi.advanceTimersByTimeAsync(0));
    boxes = [{ ...a, status: "Failed", error: authFailed }];
    page.save({ status: "Failed" });
    await page.status("Failed");
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(screen.getAllByText(authFailed.diagnosis).length).toBeGreaterThan(0);
  });

  it("asks for nothing more when the page is left", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const page = await openRun();
    page.progress(aProgress()); // plans a read
    const before = page.asked("GET /mailboxes");
    page.unmount();
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(page.asked("GET /mailboxes")).toBe(before);
  });

  it("does not ask again because of a failure that a newer answer has overtaken", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const answers: ((response: Response) => void)[] = [];
    let isSlow = false;
    const page = await openRun(running, {
      "GET /mailboxes": () => (isSlow ? new Promise((resolve) => { answers.push(resolve); }) : json(200, [a])),
    });
    isSlow = true;
    for (let i = 0; i < 2; i++) {
      page.progress(aProgress());
      await act(() => vi.advanceTimersByTimeAsync(5000));
    }
    await act(async () => answers[1](json(200, [a])));
    await act(async () => answers[0](refusal(500, "INTERNAL", "Something went wrong on the server.")));
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(answers).toHaveLength(2);
  });

  it("follows a new run after one that has ended, also in the other mode", async () => {
    let job: Partial<Migration> = { ...running, status: "Completed" };
    const page = await openRun(job, { "GET ": () => json(200, aMigration(job)) });
    job = repairing;
    page.progress(repairing.progress!, { mode: "reconcile" });
    page.status("Running");
    expect(heading()).toHaveTextContent("Checking and repairing your mail");
    expect(button("Pause")).toBeInTheDocument();
    expect(screen.getByText("Check and repair")).toBeInTheDocument(); // above the steps
  });

  it("shows everything but the chart when its file is gone after an update of the server", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    vi.doMock("./ThroughputChart", () => { throw new Error("Failed to fetch dynamically imported module"); });
    const page = await openRun({ ...running, progress: aProgress({ msgPerMin: 5 }) });
    page.progress(aProgress({ msgPerMin: 7 }));
    page.progress(aProgress({ msgPerMin: 9 }));
    await waitFor(() => expect(log).toHaveBeenCalled());
    expect(heading()).toHaveTextContent("Copying your mail");
    expect(button("Pause")).toBeInTheDocument();
    expect(button("Cancel")).toBeInTheDocument();
    expect(screen.queryByRole("figure")).not.toBeInTheDocument();
    vi.doUnmock("./ThroughputChart");
  });

  it("draws the last 30 rates", async () => {
    const drawn = vi.fn<(props: { samples: { rate: number }[] }) => null>(() => null);
    vi.doMock("./ThroughputChart", () => ({ default: drawn }));
    vi.resetModules();
    const { RateChart } = await import("./StepRun");
    const { rerender } = render(<RateChart progress={null} isLost={false} />);
    // A line at 0 says nothing.
    for (let i = 1; i <= 3; i++) rerender(<RateChart progress={aProgress({ msgPerMin: 0 })} isLost={false} />);
    expect(screen.queryByText("Messages a minute")).not.toBeInTheDocument();
    for (let i = 1; i <= 40; i++) rerender(<RateChart progress={aProgress({ msgPerMin: i })} isLost={false} />);
    await waitFor(() => expect(drawn).toHaveBeenCalled());
    expect(drawn.mock.lastCall![0].samples.map(({ rate }) => rate)).toEqual(Array.from({ length: 30 }, (_, i) => i + 11));
    vi.doUnmock("./ThroughputChart");
    vi.resetModules();
  });

  it("asks before it cancels, and closes the question when the run ends or the server refuses", async () => {
    let cancel = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    const [pause, resume] = [later(), later()];
    const page = await openRun(running, { "POST /cancel": () => cancel(), "POST /pause": pause.answer, "POST /resume": resume.answer });
    const isAsking = () => [says(QUESTION), !!button("Yes, cancel"), !!button("Go back"), !button("Pause"), !button("Cancel")];
    const [yes, no] = [Array(5).fill(true), Array(5).fill(false)];
    await press("Cancel");
    expect(isAsking()).toEqual(yes);
    expect(screen.queryByText(/You can close this page/)).not.toBeInTheDocument();
    await press("Go back");
    expect(isAsking()).toEqual(no);

    await press("Cancel");
    page.status("Completed");
    page.progress(aProgress({ migrated: 0 }));
    page.status("Running"); // a new run
    expect(isAsking()).toEqual(no);

    await press("Cancel");
    await press("Yes, cancel");
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(isAsking()).toEqual(no);
    expect(button("Cancel")).toHaveFocus();

    await press("Pause");
    expect(button("Pausing…")).toHaveAttribute("aria-disabled", "true");
    expect(screen.getByText(/You can close this page/)).toHaveTextContent(/^You can close this page\.$/);
    await press("Cancel"); // the answer to Pause is not there yet
    expect(button("Yes, cancel")).not.toBeInTheDocument();
    await pause.finish({ status: "Paused" });
    const paused = "Nothing more is copied until you press Resume. You can close this page.";
    expect(screen.getByText(paused)).toBeInTheDocument();
    await press("Resume");
    expect(button("Resuming…")).toBeInTheDocument();
    expect(screen.getByText(paused)).toBeInTheDocument();
    await resume.finish({ status: "Paused" });

    cancel = () => json(200, aMigration({ ...running, cancelling: true }));
    await press("Cancel");
    await press("Yes, cancel");
    expect(chip("Cancelling")).toBeInTheDocument();
  });

  it("does not close the question while the cancel is under way", async () => {
    const cancel = later();
    await openRun(running, { "POST /cancel": cancel.answer });
    await press("Cancel");
    await press("Yes, cancel");
    expect(button("Cancelling…")).toHaveAttribute("aria-disabled", "true");
    await press("Go back");
    await userEvent.keyboard("{Escape}");
    expect(says(QUESTION)).toBe(true);
    await cancel.finish({ cancelling: true });
    expect(chip("Cancelling")).toBeInTheDocument();
  });

  it("sends one call for a double click and for a held Enter", async () => {
    const page = await openRun(running, { "POST /pause": (save) => save({ status: "Paused" }), "POST /cancel": (save) => save({ cancelling: true }) });
    const calls = () => page.sent().map(([call]) => call);
    // The answer is there before the second click.
    fireEvent.click(screen.getByRole("button", { name: "Pause" }), { detail: 1 });
    await screen.findByRole("button", { name: "Resume" });
    fireEvent.click(screen.getByRole("button", { name: "Resume" }), { detail: 2 });
    expect(calls()).toEqual(["POST /pause"]);
    await userEvent.dblClick(screen.getByRole("button", { name: "Cancel" }));
    expect(calls()).toEqual(["POST /pause"]);
    expect(button("Yes, cancel")).toBeInTheDocument();
    await userEvent.keyboard("{Escape}{Enter>8/}");
    expect(calls()).toEqual(["POST /pause"]);
    expect(button("Yes, cancel")).toBeInTheDocument(); // the rest of the held key did not go back
  });

  it("keeps its one stream, and closes it when the person leaves", async () => {
    const page = await openRun(running, { "POST /pause": (save) => save({ status: "Paused" }) });
    await press("Pause");
    expect(page.streams.map((stream) => stream.url)).toEqual([`/api/v1/events?migrationId=${id}`]);
    page.unmount();
    expect(page.streams[0].readyState).toBe(FakeEventSource.CLOSED);
  });

  it.each<[JobStatus, string]>([["Draft", "scope"], ["AwaitingApproval", "review"]])("is no page for a job that has not started: %s", async (status, step) => {
    fakeEventSource();
    const page = await openStep("run", { ...ready, mailboxCount: 0, status });
    await waitFor(() => expect(page.step()).toBe(step));
  });

  it("names the job in the title of the tab", async () => {
    const page = await openRun();
    expect(document.title).toBe("Copying: alice@example.com - EMaigrator");
    page.status("Completed");
    expect(document.title).toBe("Finished: alice@example.com - EMaigrator");
    page.unmount();
    await openRun({ ...running, isBatch: true, mailboxCount: 20 });
    expect(document.title).toBe("Copying: 20 mailboxes - EMaigrator");
  });
});
