import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, type MockInstance, vi } from "vitest";
import { ApiError } from "../api/client";
import * as api from "../api/migrations";
import type { AuditEntry, LedgerStatus, PageOf } from "../api/types";
import { aMigration, anExplained } from "../test/fixtures";
import { AuditTable, MessageLog, type MessageLogProps } from "./AuditTable";

const entry: AuditEntry = {
  id: "1", mailboxId: "b1", messageId: "m-1@example.com", sizeBytes: null, error: null, status: "Migrated",
  subject: "Re: invoice 4521", date: "2024-03-12T00:00:00Z", sourceFolder: ["Archive", "2024"], destFolder: ["Archive", "2024"],
};
const rows = () => screen.getAllByRole("rowheader").map((cell) => cell.closest("tr")!);
/** What stands under "Result". */
const results = () => rows().map((row) => within(row).getAllByRole("cell")[0].textContent);

describe("AuditTable", () => {
  it("renders subjects as escaped text, never as HTML", () => {
    const { container } = render(<AuditTable entries={[{ ...entry, subject: "<script>alert('xss')</script>" }]} />);
    expect(screen.getByText("<script>alert('xss')</script>")).toBeInTheDocument();
    expect(container.querySelector("script")).toBeNull();
  });

  it("g67_every_status_is_shown", () => {
    const all = ["Pending", "Writing", "Migrated", "Skipped", "Failed", "Moved" as LedgerStatus] as const;
    const entries = all.map((status, i) => ({ ...entry, id: String(i), status }));
    const { rerender } = render(<AuditTable entries={entries} isProven />);
    expect(results()).toEqual(["Not reached", "Not reached", "At the destination", "Already there", "Failed", "Moved"]);
    rerender(<AuditTable entries={entries} isRunning />);
    expect(results().slice(0, 2)).toEqual(["Not copied yet", "Copying"]);
  });

  it("does not say of a message that it is there when nobody has checked", () => {
    const both = [entry, { ...entry, id: "2", status: "Skipped" as const }];
    const looks = () => rows().map((row) => [row.querySelector("svg.lucide-check") !== null, row.querySelector(".text-success") !== null]);
    const { rerender } = render(<AuditTable entries={both} />);
    expect(results()).toEqual(["Copied", "Already there"]);
    expect(looks()).toEqual([[false, false], [false, false]]);
    rerender(<AuditTable entries={both} isProven />);
    expect(looks()).toEqual([[true, true], [true, true]]);
  });

  it("shows the day in the time zone of the person, as the rest of the page", () => {
    vi.stubEnv("TZ", "Asia/Karachi");
    render(<AuditTable entries={[{ ...entry, date: "2026-12-31T21:00:00Z" }]} />);
    expect(rows()[0]).toHaveTextContent("1 January 2027");
    vi.unstubAllEnvs();
  });

  it("does not draw thousands of rows again for a key in the search field", () => {
    let reads = 0;
    const entries = [{ ...entry, get subject() { reads++; return "Mail"; } }];
    const { rerender } = render(<AuditTable entries={entries} />);
    const before = reads;
    rerender(<AuditTable entries={entries} />);
    expect(reads).toBe(before);
  });

  it("says why a message failed or was left out", () => {
    const error = anExplained({ diagnosis: "The message was deleted at the source." });
    render(<AuditTable entries={[{ ...entry, status: "Failed", error: anExplained() }, { ...entry, id: "2", status: "Skipped", error }]} />);
    expect(results()).toEqual(["FailedThe message is too large.", "The message was deleted at the source."]);
  });

  it("shows where a message was and where it is now", () => {
    render(<AuditTable entries={[entry, { ...entry, id: "2", destFolder: ["Archive", "2024_"] }]} sources={new Map([["b1", "a@old.com"]])} />);
    const folders = rows().map((row) => within(row).getAllByRole("cell")[1].textContent);
    expect(folders).toEqual(["Archive › 2024a@old.com", "Archive › 2024copied to Archive › 2024_a@old.com"]);
    // On a narrow screen it scrolls by itself, also by keyboard.
    expect(screen.getByRole("region", { name: "Message log" })).toHaveAttribute("tabindex", "0");
  });

  it("names no new folder of a message that was not copied", () => {
    render(<AuditTable entries={[{ ...entry, status: "Failed", destFolder: ["Archive", "2024_"] }]} />);
    expect(rows()[0]).not.toHaveTextContent("copied to");
  });

  it("names a message by its ID when there is no subject, which can also be one that is forgotten", () => {
    render(<AuditTable entries={[{ ...entry, subject: null }, { ...entry, id: "2", subject: null, messageId: null }]} />);
    expect(rows().map((row) => row.querySelector("th")!.textContent)).toEqual(["m-1@example.com", "No Message-ID"]);
  });
});

describe("MessageLog", () => {
  const job = aMigration({ status: "Completed", storeSubjects: true });
  const page = (ids: string[], nextAfter: string | null = null): PageOf<AuditEntry> => ({ items: ids.map((id) => ({ ...entry, id, subject: `Mail ${id}` })), nextAfter });
  const shown = () => rows().map((row) => row.querySelector("th")!.textContent);
  const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
  const type = (value: string) => fireEvent.change(screen.getByRole("searchbox"), { target: { value } });
  const press = (name: string) => act(async () => fireEvent.click(screen.getByRole("button", { name })));
  const said = () => screen.getByRole("status").textContent;
  let getAudit: MockInstance<typeof api.getAudit>;

  beforeEach(() => {
    vi.useFakeTimers();
    getAudit = vi.spyOn(api, "getAudit").mockResolvedValue(page(["1", "2"]));
  });
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); });

  const NOT_PROVEN = "Copied: by this run or an earlier one. It does not say that the message is still there.";
  const FORGOTTEN = "Subjects are deleted before the rest of the log. A search by subject finds only messages that still have one.";

  async function open(change = {}, more: Partial<MessageLogProps> = {}) {
    const all = render(<MessageLog job={{ ...job, ...change }} sources={null} missing={0} {...more} />);
    await pass(0);
    return all;
  }

  it("says why it can have more messages than the numbers above", async () => {
    const REST = "This also counts messages that this run did not reach, or that are no longer in the old mailbox.";
    const { items } = page(["1", "2"]);
    const gone = { code: "SOURCE_MESSAGE_GONE", detail: "engine:source-gone", diagnosis: "It is gone.", suggestion: "", helpUrl: null };
    for (const [row, change, text] of [
      [{ status: "Pending" }, {}, `2 messages. ${REST}`], [{ status: "Skipped", error: gone }, {}, `2 messages. ${REST}`],
      [{ status: "Skipped" }, {}, "2 messages."], [{ status: "Failed", error: gone }, {}, "2 messages."],
      [{ status: "Pending" }, { status: "Running" }, "2 messages."], // they are still to come
    ] as const) {
      getAudit.mockResolvedValue({ items: [items[0], { ...items[1], ...row }], nextAfter: null });
      const { unmount } = await open(change);
      expect(said()).toBe(text);
      unmount();
    }
  });

  it("waits until the person stops typing, and drops the search before it", async () => {
    await open();
    expect(getAudit).toHaveBeenCalledTimes(1);
    expect(said()).toBe("2 messages.");
    getAudit.mockReturnValue(new Promise(() => {}));
    type("in");
    await pass(200);
    type("inv");
    await pass(299);
    expect(getAudit).toHaveBeenCalledTimes(1);
    await pass(1);
    expect(getAudit).toHaveBeenCalledTimes(2);
    expect(getAudit.mock.lastCall!.slice(0, 2)).toEqual([job.id, { q: "inv", failuresOnly: false }]);
    expect(said()).toBe("Searching…");
    const signal = getAudit.mock.lastCall![2]!;
    expect(signal.aborted).toBe(false);
    type("invo");
    expect(signal.aborted).toBe(true);
  });

  it("drops an answer that comes after a newer search", async () => {
    await open();
    let answer: (page: PageOf<AuditEntry>) => void = () => {};
    getAudit.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; })).mockResolvedValueOnce(page(["9"]));
    type("old");
    await pass(300);
    type("new");
    await pass(300);
    await act(async () => answer(page(["5"])));
    expect(shown()).toEqual(["Mail 9"]);
  });

  it("lets the server stop a search that nobody waits for", async () => {
    getAudit.mockRestore();
    const fetchMock = vi.fn<(path: string, init: RequestInit) => Promise<Response>>(() => new Promise(() => {}));
    vi.stubGlobal("fetch", fetchMock);
    await open();
    const { signal } = fetchMock.mock.lastCall![1];
    expect(signal!.aborted).toBe(false);
    type("x");
    expect(signal!.aborted).toBe(true);
    vi.unstubAllGlobals();
  });

  it("says what Copied means after a run that proved nothing", async () => {
    const first = await open();
    expect(results()).toEqual(["Copied", "Copied"]);
    expect(screen.getByText(NOT_PROVEN)).toBeInTheDocument();
    first.unmount();
    const proven = await open({}, { isProven: true });
    expect(results()).toEqual(["At the destination", "At the destination"]);
    expect(screen.queryByText(NOT_PROVEN)).not.toBeInTheDocument();
    proven.unmount();
    const some = await open({}, { missing: 2 });
    expect(results()).toEqual(["Copied", "Copied"]);
    expect(screen.getByText(/2 of the copied messages are not at the destination any more\. The log cannot tell which\. The table Folders shows in which folders they are missing\./)).toBeInTheDocument();
    expect(screen.queryByText(NOT_PROVEN)).not.toBeInTheDocument(); // the sentence above says more
    some.unmount();
    getAudit.mockResolvedValue({ items: [{ ...entry, status: "Pending" }, { ...entry, id: "2" }], nextAfter: null });
    await open({ status: "Running" });
    expect(results()).toEqual(["Not copied yet", "Copied"]);
    expect(screen.queryByText(NOT_PROVEN)).not.toBeInTheDocument();
  });

  it("says that subjects are forgotten earlier, also when a search finds nothing", async () => {
    const all = await open();
    expect(screen.queryByText(FORGOTTEN)).not.toBeInTheDocument();
    all.unmount();
    getAudit.mockResolvedValue({ items: [{ ...entry, subject: null }], nextAfter: null });
    const old = await open();
    expect(screen.getByText(FORGOTTEN)).toBeInTheDocument();
    getAudit.mockResolvedValue(page([]));
    type("invoice");
    await pass(300);
    expect(said()).toBe("No message fits this search.");
    expect(screen.getByText(FORGOTTEN)).toBeInTheDocument();
    old.unmount();
    getAudit.mockResolvedValue({ items: [{ ...entry, subject: null }], nextAfter: null });
    await open({ storeSubjects: false });
    expect(screen.queryByText(FORGOTTEN)).not.toBeInTheDocument();
  });

  it("finds a folder by the name that this page shows", async () => {
    await open();
    type(" Archive › 2024 ");
    await pass(300);
    expect(getAudit.mock.lastCall![1]).toMatchObject({ q: "Archive/2024" });
  });

  it("shows only the failed messages when asked", async () => {
    await open();
    getAudit.mockResolvedValue(page([]));
    fireEvent.click(screen.getByRole("checkbox", { name: "Only failed messages" }));
    await pass(0);
    expect(getAudit.mock.lastCall![1]).toEqual({ q: "", failuresOnly: true });
    expect(said()).toBe("No message failed.");
    type("x");
    await pass(300);
    expect(said()).toBe("No failed message fits this search.");
  });

  it("has the search and the filter on paper only when one of them is set", async () => {
    await open();
    const onPaper = () => screen.getByRole("searchbox").closest(".print\\:hidden") === null;
    expect(onPaper()).toBe(false);
    type("x");
    expect(onPaper()).toBe(true);
    type(" ");
    expect(onPaper()).toBe(false);
    fireEvent.click(screen.getByRole("checkbox", { name: "Only failed messages" }));
    expect(onPaper()).toBe(true);
  });

  it("says that a search or a log has nothing", async () => {
    getAudit.mockResolvedValue(page([]));
    await open();
    expect(said()).toBe("No message is in the log.");
    expect(screen.queryByRole("table")).not.toBeInTheDocument();
    type("x");
    await pass(300);
    expect(said()).toBe("No message fits this search.");
  });

  it("goes on behind the last row, and the focus goes to the first new one", async () => {
    getAudit.mockResolvedValue(page(["1", "2"], "2"));
    await open();
    expect(said()).toBe("The first 2 messages.");
    getAudit.mockResolvedValue(page(["3"]));
    await press("Load more");
    expect(getAudit.mock.lastCall![1]).toEqual({ q: "", failuresOnly: false, after: "2" });
    expect(shown()).toEqual(["Mail 1", "Mail 2", "Mail 3"]);
    expect(rows()[2]).toHaveFocus();
    expect(said()).toBe("3 messages.");
    expect(screen.queryByRole("button", { name: "Load more" })).not.toBeInTheDocument();
  });

  it("drops more rows that arrive after a new search or the end of the run, and lets the next ones load", async () => {
    getAudit.mockResolvedValue(page(["1"], "1"));
    const { rerender } = await open({ status: "Running" });
    let answer: (page: PageOf<AuditEntry>) => void = () => {};
    getAudit.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
    await press("Load more");
    expect(screen.getByRole("button", { name: "Loading…" })).toHaveAttribute("aria-disabled", "true");
    const signal = getAudit.mock.lastCall![2]!;
    getAudit.mockResolvedValue(page(["1", "2"], "2"));
    rerender(<MessageLog job={job} sources={null} missing={0} />); // its first rows are read again
    await pass(0);
    expect(signal.aborted).toBe(true);
    await act(async () => answer(page(["9"])));
    expect(shown()).toEqual(["Mail 1", "Mail 2"]);
    expect(rows().some((row) => row === document.activeElement)).toBe(false);
    getAudit.mockResolvedValue(page(["3"]));
    await press("Load more");
    expect(shown()).toEqual(["Mail 1", "Mail 2", "Mail 3"]);
  });

  it("has no button for more while a search is under way, and forgets a failure of the list before", async () => {
    getAudit.mockResolvedValue(page(["1"], "1"));
    await open();
    getAudit.mockRejectedValueOnce(new ApiError(0, "The server cannot be reached."));
    await press("Load more");
    expect(screen.getByRole("alert")).toHaveTextContent("The server cannot be reached.");
    expect(shown()).toEqual(["Mail 1"]);
    getAudit.mockReturnValue(new Promise(() => {}));
    type("x");
    await pass(300);
    expect(screen.queryByRole("button", { name: /Load/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("starts again from its first row when the run ends", async () => {
    getAudit.mockResolvedValue(page(["1"], "1"));
    const { rerender } = await open({ status: "Running" });
    getAudit.mockResolvedValue(page(["2"]));
    await press("Load more");
    expect(shown()).toEqual(["Mail 1", "Mail 2"]);
    getAudit.mockResolvedValue(page(["0", "1", "2"]));
    rerender(<MessageLog job={job} sources={null} missing={0} />);
    await pass(0);
    expect(getAudit.mock.lastCall![1]).toEqual({ q: "", failuresOnly: false });
    expect(shown()).toEqual(["Mail 0", "Mail 1", "Mail 2"]);
  });

  it("says why it could not be read, and tries again", async () => {
    getAudit.mockRejectedValue(new ApiError(0, "The server cannot be reached."));
    await open();
    expect(screen.getByRole("alert")).toHaveTextContent("The server cannot be reached.");
    getAudit.mockResolvedValue(page(["1"]));
    await press("Try again");
    await pass(0);
    expect(shown()).toEqual(["Mail 1"]);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("searchbox")).toHaveFocus();
  });

  it("offers no search by subject when the job keeps none", async () => {
    await open({ storeSubjects: false });
    expect(screen.getByRole("searchbox", { name: "Search by folder or Message-ID" })).toBeInTheDocument();
    expect(screen.getByText(/does not store subjects, so the log shows the Message-ID of each message/)).toBeInTheDocument();
    expect(screen.getAllByRole("columnheader")[0]).toHaveTextContent("Message-ID");
  });
});
