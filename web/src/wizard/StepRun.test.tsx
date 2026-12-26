import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { JobStatus, MailboxProgress, Migration, Progress, StreamEvents } from "../api/types";
import { json, refusal } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMailbox, aMigration, aProgress } from "../test/fixtures";
import { authFailed, openStep, ready } from "../test/wizard";

const { id } = aMigration();
const running: Partial<Migration> = { ...ready, status: "Running", progress: aProgress() };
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
const row = (address: string) => screen.getByRole("rowheader", { name: address }).closest("tr")!;
const heading = () => screen.getByRole("heading", { level: 2 });
/** The state of the job, which stands beside the heading. */
const chip = (text: string) => within(heading().parentElement!).queryByText(text);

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
    const page = await openRun({ ...running, isBatch: true, mailboxCount: 2, progress: aProgress({ total: 10, msgPerMin: 5 }) }, {}, [a, waiting]);
    const note = /^1 of 2 mailboxes is not counted yet\./;
    expect(screen.getByText(note)).toBeInTheDocument();
    expect(row("b@old.com")).toHaveTextContent("Not counted yet");
    expect(screen.queryByText(/left$/)).not.toBeInTheDocument();
    page.progress(aProgress({ msgPerMin: 5 }), { mailbox: { ...b, status: "Running" } });
    expect(screen.queryByText(note)).not.toBeInTheDocument();
    expect(screen.getByText("About 3 minutes left")).toBeInTheDocument();
    page.progress(aProgress({ msgPerMin: 5 }), { mailbox: waiting });
    page.status("Cancelled");
    expect(screen.queryByText(note)).not.toBeInTheDocument();
  });

  it("g58_the_run_screen_lists_every_mailbox", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let boxes = [a, b];
    const page = await openRun({ ...running, isBatch: true, mailboxCount: 2 }, { "GET /mailboxes": () => json(200, boxes) });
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
    expect(failed.getByText(authFailed.diagnosis)).toBeInTheDocument();
    expect(failed.getByText(authFailed.suggestion)).toBeInTheDocument();
    expect(failed.getByRole("link", { name: /^Read the guide/ })).toHaveAttribute("href", authFailed.helpUrl);
    expect(row("b@old.com")).toHaveTextContent("Waiting for the mail server until 14:05");
    expect(row("b@old.com")).not.toHaveTextContent(authFailed.diagnosis);
    // The time has come, and nothing else was told.
    await act(() => vi.advanceTimersByTimeAsync(5 * 60_000));
    expect(row("b@old.com")).not.toHaveTextContent("Waiting for");
  });

  it("says that the mail server asks for a pause", async () => {
    const page = await openRun({ ...running, progress: aProgress({ throttled: true }) });
    const text = "The mail server asks for a pause. The work goes on by itself.";
    expect(screen.getByText(text)).toBeInTheDocument();
    page.progress(aProgress());
    expect(screen.queryByText(text)).not.toBeInTheDocument();
  });

  it("g59_a_finished_run_links_to_its_results", async () => {
    const ends: [JobStatus, string][] = [
      ["Completed", "complete"], ["Partial", "ended: needs your decision"], ["Failed", "failed"], ["Cancelled", "cancelled"],
    ];
    for (const [status, end] of ends) {
      for (const [job, what] of [[running, "Copy"], [repairing, "Check and repair"]] as const) {
        const page = await openRun(job);
        page.status(status);
        expect(heading()).toHaveTextContent(new RegExp(`^${what} ${end}$`));
        expect(screen.getByRole("link", { name: "See the results" })).toHaveAttribute("href", `/migrations/${id}/results`);
        expect(button(/Pause|Resume|Cancel/)).not.toBeInTheDocument();
        expect(screen.queryByText(/You can close this page/)).not.toBeInTheDocument();
        page.unmount();
      }
    }
  });

  it.each<[string, JobStatus, Progress, string, string]>([
    ["nothing counted yet", "Running", aProgress({ total: 0, migrated: 0 }), "0", "Counting the messages"],
    ["an empty mailbox", "Completed", aProgress({ total: 0, migrated: 0 }), "100", "0 of 0 messages"],
    ["one message", "Completed", aProgress({ total: 1, migrated: 1 }), "100", "1 of 1 message"],
    ["one of a thousand is open", "Running", aProgress({ total: 1000, migrated: 990, skipped: 8, failed: 1 }), "99", "999 of 1,000 messages"],
    ["all that is known is done, but the run goes on", "Running", aProgress({ migrated: 20 }), "99", "20 of 20 messages"],
    ["more than a million", "Partial", aProgress({ total: 1234567, migrated: 1234566 }), "99", "1,234,566 of 1,234,567 messages"],
  ])("shows 100 percent only when nothing is open: %s", async (_, status, progress, percent, text) => {
    await openRun({ ...running, status, progress });
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", percent);
    expect(screen.getByText(`${percent}%`)).toBeInTheDocument();
    expect(screen.getByText(text)).toBeInTheDocument();
  });

  it("shows what was copied, was there already and failed", async () => {
    await openRun({ ...running, progress: aProgress({ total: 5000, migrated: 1200, skipped: 34, failed: 5, msgPerMin: 1402 }) });
    const tiles = Object.fromEntries(screen.getAllByRole("term").map((term) => [term.textContent, term.nextElementSibling!.textContent]));
    expect(tiles).toEqual({ Copied: "1,200", "Already there or skipped": "34", Failed: "5", "Messages a minute": "1,402" });
    expect(screen.getByText("1,239 of 5,000 messages")).toBeInTheDocument();
  });

  it("follows a check and repair by its folders", async () => {
    const page = await openRun(repairing);
    expect(heading()).toHaveTextContent("Checking and repairing your mail");
    expect(chip("Checking")).toBeInTheDocument();
    expect(screen.getByRole("progressbar")).toHaveAttribute("aria-valuenow", "99");
    expect(screen.getByText("649 of 650 folders")).toBeInTheDocument();
    expect(screen.getByText("3,171 of 4,000 messages")).toBeInTheDocument();
    const tiles = Object.fromEntries(screen.getAllByRole("term").map((term) => [term.textContent, term.nextElementSibling!.textContent]));
    expect(tiles).toEqual({
      Copied: "318", "Attachments added": "12", "Already there or skipped": "2,840", Failed: "1", "Messages a minute": "0",
    });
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
    await press("Really cancel? Copied mail stays.");
    for (let isAgain = false; ; isAgain = true) {
      expect(screen.getByText("Cancelling. Mail in progress ends first.", { selector: ":not([role])" })).toBeInTheDocument();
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
    // A cancel is not taken back. This event was read before it.
    page.progress(aProgress());
    expect(chip("Cancelling")).toBeInTheDocument();
    page.status("Cancelled");
    expect(chip("Cancelled")).toBeInTheDocument();
    // A new run is not cancelled.
    page.progress(aProgress({ migrated: 0 }));
    page.status("Running");
    expect(chip("Copying")).toBeInTheDocument();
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
    await waitFor(() => expect(heading()).toHaveTextContent("Copy complete"));
    expect(screen.getByRole("alert")).toHaveTextContent("This is not possible at this point of the migration.");
    expect(heading()).toHaveFocus();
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

  it("api_new_3_an_old_browser_cache_changes_nothing", async () => {
    sessionStorage.setItem(`em-run:${id}`, JSON.stringify({ status: "Completed", progress: aProgress({ migrated: 20, percent: 100 }), activity: [] }));
    await openRun();
    expect(chip("Copying")).toBeInTheDocument();
    expect(button("Pause")).toBeInTheDocument();
    expect(button("Cancel")).toBeInTheDocument();
    expect(screen.getByText("5 of 20 messages")).toBeInTheDocument();
  });

  it("g65_a_lost_stream_is_shown_and_heals", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let migrated = 5;
    const page = await openRun(running, { "GET ": () => json(200, aMigration({ ...running, progress: aProgress({ migrated }) })) });
    const notice = () => screen.queryByText("Connection lost. Showing the last known numbers.", { selector: ":not([role])" });
    page.snapshot();
    expect(notice()).not.toBeInTheDocument();
    act(() => page.streams[0].fail(FakeEventSource.CONNECTING));
    expect(notice()).toBeInTheDocument();
    expect(screen.getByText("5 of 20 messages")).toBeInTheDocument();
    migrated = 9;
    await act(() => vi.advanceTimersByTimeAsync(10_000));
    expect(screen.getByText("9 of 20 messages")).toBeInTheDocument();
    expect(notice()).toBeInTheDocument();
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
    expect(heading()).toHaveTextContent("Copy complete");
    expect(row("a@old.com")).toHaveTextContent("10 of 10");
    expect(page.streams).toHaveLength(2);
  });

  it("follows a new run after one that has ended, also in the other mode", async () => {
    const page = await openRun({ ...running, status: "Completed" });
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
    expect(button("Really cancel? Copied mail stays.")).toBeInTheDocument();
    await userEvent.keyboard("{Escape}{Enter>9/}");
    expect(calls()).toEqual(["POST /pause"]);
    expect(button("Really cancel? Copied mail stays.")).toBeInTheDocument();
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
    expect(document.title).toBe("Complete: alice@example.com - EMaigrator");
    page.unmount();
    await openRun({ ...running, isBatch: true, mailboxCount: 20 });
    expect(document.title).toBe("Copying: 20 mailboxes - EMaigrator");
  });
});
