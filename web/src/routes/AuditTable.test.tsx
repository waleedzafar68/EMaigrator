import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, type MockInstance, vi } from "vitest";
import { ApiError } from "../api/client";
import * as api from "../api/migrations";
import type { AuditEntry, LedgerStatus, PageOf } from "../api/types";
import { aMigration, anExplained } from "../test/fixtures";
import { AuditTable, MessageLog } from "./AuditTable";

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
    const { rerender } = render(<AuditTable entries={entries} />);
    expect(results()).toEqual(["Not reached", "Not reached", "At the destination", "Already there", "Failed", "Moved"]);
    rerender(<AuditTable entries={entries} isRunning />);
    expect(results().slice(0, 2)).toEqual(["Not copied yet", "Copying"]);
  });

  it("does not say of a message that it is there when some are missing and nobody knows which", () => {
    render(<AuditTable entries={[entry]} isMissing />);
    expect(results()).toEqual(["Copied"]);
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

  it("names a message by its ID when there is no subject, which can also be one that is forgotten", () => {
    render(<AuditTable entries={[{ ...entry, subject: null }, { ...entry, id: "2", subject: null, messageId: null }]} />);
    expect(rows().map((row) => row.querySelector("th")!.textContent)).toEqual(["m-1@example.com", "No message ID"]);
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

  async function open(change = {}) {
    const all = render(<MessageLog job={{ ...job, ...change }} sources={null} missing={0} />);
    await pass(0);
    return all;
  }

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
    expect(screen.getByRole("searchbox", { name: "Search by folder or message ID" })).toBeInTheDocument();
    expect(screen.getByText(/does not store subjects, so the log shows the ID of each message/)).toBeInTheDocument();
  });
});
