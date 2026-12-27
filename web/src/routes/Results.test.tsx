import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AuditEntry, FolderResult, JobStatus, MailboxProgress, Migration, Results } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aFolder, aMailbox, aMigration, anExplained, aProgress, someResults } from "../test/fixtures";
import { openStep, ready } from "../test/wizard";

const { id } = aMigration();
const START = "2026-12-27T10:00:00Z";
const ended: Partial<Migration> = { ...ready, status: "Completed", startedAt: START, finishedAt: "2026-12-27T10:12:34Z" };
const done = aMailbox({ status: "Completed", total: 10, migrated: 10, startedAt: START, finishedAt: ended.finishedAt });
const other = { ...done, id: "b2", source: "b@old.com", dest: "b@new.com" };
const batch: Partial<Migration> = { ...ended, isBatch: true, mailboxCount: 2 };

type Answers = Parameters<typeof openStep>[2];

async function openResults(
  { job = {}, results = {}, boxes = [done] }: { job?: Partial<Migration>; results?: Partial<Results>; boxes?: MailboxProgress[] } = {},
  answers: Answers = {},
  step = "results",
) {
  const streams = fakeEventSource();
  const page = await openStep(step, { ...ended, ...job }, {
    "GET /mailboxes": () => json(200, boxes),
    "GET /results": () => json(200, someResults(results)),
    "GET /audit": () => json(200, { items: [], nextAfter: null }),
    ...answers,
  });
  await screen.findByRole("heading", { level: 2 });
  return { ...page, status: (status: JobStatus) => act(() => streams.at(-1)!.send("status", { migrationId: id, status })) };
}

/** The text of the smallest element that has it, also when a link is in it. */
const says = (text: string) => screen.queryAllByText((_, element) => element?.textContent === text && !element.matches("[role=status]")).length > 0;
const page = () => document.querySelector("main")!.textContent;
const tick = () => document.querySelector("svg[data-verdict=true]");
const numbers = () => Object.fromEntries(screen.getAllByRole("term").map((term) => [term.textContent, term.nextElementSibling!.textContent]));
const row = (folder: string) => within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader").find((cell) => cell.querySelector("[dir=auto]")?.textContent === folder)!.closest("tr")!;
const cells = (folder: string) => within(row(folder)).getAllByRole("cell").map((cell) => cell.textContent);
const KEEP = "Keep the old mailbox for now. See what to do next";
const TRUE = "Every message that this migration covers is at the destination.";
const FALSE = "The two mailboxes do not match yet.";
const NULL = "Not checked: the run ended before every folder was compared.";

describe("Results", () => {
  beforeEach(() => { vi.spyOn(window, "scrollTo").mockImplementation(() => {}); });
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); });

  it("g55_tick_only_when_matched_is_true", async () => {
    for (const [matched, text] of [[true, TRUE], [false, FALSE], [null, NULL]] as const) {
      const { unmount } = await openResults({ job: { status: matched ? "Completed" : "Partial" }, results: { matched, checkedAt: null } });
      expect(says(text)).toBe(true);
      expect(tick() !== null).toBe(matched === true);
      expect(says(KEEP)).toBe(matched !== true);
      for (const wrong of [TRUE, FALSE, NULL].filter((one) => one !== text)) expect(page()).not.toContain(wrong);
      unmount();
    }
  });

  it("g55_tick_only_when_matched_is_true: new mail at the source has its advice once", async () => {
    const changed = anExplained({ code: "SOURCE_CHANGED", detail: "engine:source-changed", diagnosis: "New mail arrived.", suggestion: "Run it again." });
    await openResults({ job: { status: "Partial" }, results: { matched: false }, boxes: [{ ...done, status: "Partial", error: changed }] });
    expect(says("New mail arrived. Run it again.")).toBe(true);
    expect(page().split("New mail arrived.")).toHaveLength(2);
  });

  it("says what is missing and what failed, and how to get it", async () => {
    const folders = [aFolder({ destFound: 7, destMissing: 2, failed: 1 }), aFolder({ source: ["Sent"], dest: ["Sent"], destMissing: 1 })];
    const lost = anExplained({ code: "MISSING_AT_DESTINATION", detail: "engine:missing-at-destination", diagnosis: "Not found." });
    await openResults({
      job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: lost }],
      results: { matched: false, folders, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 } },
    });
    expect(says("1 message could not be copied.")).toBe(true);
    expect(says("3 messages were copied and are not at the destination any more. Check and repair copies them again.")).toBe(true);
    expect(page()).not.toContain("Not found.");
    expect(says("Every message and what became of it. This migration does not store subjects, so the log shows the ID of each message. 3 of the copied messages are not at the destination any more. The log cannot tell which.")).toBe(true);
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Run it again" })).toHaveFocus();
  });

  const refused = anExplained({ code: "FOLDER_REFUSED", detail: "imap:command-no", diagnosis: "The server refused the folder.", suggestion: "Ask for access." });
  const closed = (name: string[]): FolderResult => aFolder({ source: name, dest: name, total: 0, migrated: 0, sourceCount: null, destFound: null, destMissing: null, error: refused });

  it("a_refused_folder_is_named_with_its_reason", async () => {
    await openResults({
      job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: refused }],
      results: { matched: null, folders: [aFolder(), closed(["Shared", "Team"])] },
    });
    expect(says("Not complete: the source refused to open Shared › Team.")).toBe(true);
    expect(tick()).toBeNull();
    // First, with the reason in the place of the three numbers. The mailbox does not say it once more.
    expect(within(screen.getByRole("region", { name: "Folders" })).getAllByRole("row")[1]).toBe(row("Shared › Team"));
    expect(cells("Shared › Team")).toEqual(["The server refused the folder.Ask for access.", "0"]);
    expect(cells("INBOX")).toEqual(["10", "10", "0", "0"]);
    expect(screen.queryByRole("heading", { name: "What went wrong" })).not.toBeInTheDocument();
  });

  it("a_refused_folder_is_named_with_its_reason: many, and in a batch with their mailbox", async () => {
    const first = await openResults({ job: { status: "Partial" }, results: { matched: null, folders: ["A", "B", "C", "D", "E"].map((name) => closed([name])) } });
    expect(says("Not complete: the source refused to open A, B, C and 2 more.")).toBe(true);
    first.unmount();
    await openResults({
      job: { ...batch, status: "Partial" }, boxes: [done, other],
      results: { matched: null, folders: [closed(["INBOX"]), { ...closed(["INBOX"]), mailboxId: "b2" }] },
    });
    expect(says("Not complete: the source refused to open INBOX (a@old.com), INBOX (b@old.com).")).toBe(true);
  });

  it("the_answer_says_when_it_was_checked", async () => {
    const at = new Date(2026, 11, 27, 10, 5).toISOString(); // the time of the browser
    const text = "Checked on 27 December 2026 at 10:05. Mail that reached the old mailbox later is not in this result.";
    for (const [matched, checkedAt, isThere] of [[true, at, true], [false, at, true], [null, at, false], [true, null, false]] as const) {
      const { unmount } = await openResults({ results: { matched, checkedAt } });
      expect(says(text), `${matched} ${checkedAt}`).toBe(isThere);
      if (!isThere) expect(page()).not.toContain("Checked on");
      unmount();
    }
  });

  it("says when the folders with numbers were compared, although others were not", async () => {
    const checkedAt = new Date(2026, 11, 27, 10, 5).toISOString();
    const compared = "The folders with numbers were compared on 27 December 2026 at 10:05 or later.";
    const without = { sourceCount: null, destFound: null, destMissing: null };
    const folders = [aFolder(), aFolder({ source: ["Sent"], dest: ["Sent"], ...without })];
    const some = await openResults({ job: { status: "Failed" }, results: { matched: null, checkedAt, folders } });
    expect(says(NULL)).toBe(true);
    expect(says(compared)).toBe(true);
    some.unmount();
    const none = await openResults({ job: { status: "Failed" }, results: { matched: null, checkedAt, folders: [folders[1]] } });
    expect(page()).not.toContain("were compared on");
    none.unmount();
    await openResults({ job: { dataDeletedAt: checkedAt }, results: { matched: null, checkedAt, folders } });
    expect(page()).not.toContain("were compared on");
  });

  it("a_job_without_a_folder_says_so", async () => {
    await openResults({ results: { matched: null, folders: [], checkedAt: null } });
    expect(says("No folder was in the scope of this migration.")).toBe(true);
    // Another run would copy nothing either.
    expect(says("Keep the old mailbox for now. To copy mail, choose other folders in a new migration. Start a new migration")).toBe(true);
    expect(screen.queryByRole("region", { name: "Folders" })).not.toBeInTheDocument();
  });

  it("a_renamed_folder_shows_its_new_name", async () => {
    await openResults({ results: { folders: [aFolder({ source: ["Projects", "a:b"], dest: ["Projects", "a_b"] }), aFolder()] } });
    expect(row("Projects › a:b")).toHaveTextContent("copied to Projects › a_b");
    expect(row("INBOX")).not.toHaveTextContent("copied to");
  });

  it("shows the four numbers of the run, and how long it took", async () => {
    await openResults({ results: { counts: { total: 3201, migrated: 3180, skipped: 18, failed: 3 } } });
    expect(numbers()).toEqual({ Copied: "3,180", "Already there": "18", Failed: "3", Total: "3,201" });
    expect(says("Took 12:34")).toBe(true);
    expect(page()).not.toContain("did not finish");
  });

  it("leaves the total out when a mailbox did not end, and counts those that never began", async () => {
    const never = (nr: number) => ({ ...other, id: `n${nr}`, source: `n${nr}@old.com`, status: "Cancelled" as const, startedAt: null });
    await openResults({
      job: { ...batch, status: "Cancelled", mailboxCount: 4 }, boxes: [{ ...done, status: "Cancelled" }, never(1), never(2), never(3)],
      results: { matched: null, counts: { total: 9, migrated: 4, skipped: 0, failed: 0 } },
    });
    expect(numbers()).toEqual({ Copied: "4", "Already there": "0", Failed: "0" });
    expect(says("This run did not finish. Messages that it had not reached are in none of these numbers.")).toBe(true);
    expect(says("3 mailboxes were not started in this run.")).toBe(true);
    expect(says(KEEP)).toBe(true);
  });

  it("says how many messages got their attachments in a check and repair", async () => {
    const progress = aProgress({ reconcile: { foldersDone: 1, folderTotal: 1, copied: 1, backfilled: 2, skipped: 3 } });
    await openResults({ job: { mode: "reconcile", progress } });
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Check and repair complete");
    expect(says("2 messages that were already there got their missing attachments.")).toBe(true);
  });

  it("shows why each mailbox did not end well, once for each reason", async () => {
    const lost = anExplained({ code: "IMAP_AUTH_FAILED", detail: "imap:no", diagnosis: "The sign-in was refused.", suggestion: "Check the password." });
    const boxes = ["a", "b", "c", "d", "e"].map((name) => ({ ...done, id: name, source: `${name}@old.com`, status: "Failed" as const, error: lost }));
    await openResults({ job: { ...batch, status: "Failed", mailboxCount: 5 }, boxes, results: { matched: null, folders: [] } });
    const list = screen.getByRole("heading", { name: "What went wrong" }).parentElement!;
    expect(within(list).getAllByRole("listitem")).toHaveLength(1);
    expect(list).toHaveTextContent("a@old.com, b@old.com, c@old.com and 2 more");
    expect(list).toHaveTextContent("The sign-in was refused.Check the password.");
  });

  it("f3_failure_shows_what_happened_and_what_to_do", async () => {
    await openResults({ job: { status: "Partial" }, results: { matched: false, failures: [{ error: anExplained(), count: 12 }] } });
    const list = screen.getByRole("heading", { name: "Why messages failed" }).parentElement!;
    expect(list).toHaveTextContent("12 messagesThe message is too large.Copy it by hand.");
    expect(list).not.toHaveTextContent("MESSAGE_TOO_LARGE");
    await userEvent.click(within(list).getByRole("button", { name: "Technical details" }));
    expect(list).toHaveTextContent("MESSAGE_TOO_LARGE graph:413");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument(); // it is no news
  });

  it("f12_failure_links_to_its_help_page", async () => {
    const helpUrl = "https://emaigrator.com/docs/errors/";
    await openResults({
      job: { status: "Partial" },
      results: { matched: false, failures: [{ error: anExplained({ helpUrl }), count: 2 }, { error: anExplained({ detail: "graph:400" }), count: 1 }] },
    });
    const [first, second] = within(screen.getByRole("heading", { name: "Why messages failed" }).parentElement!).getAllByRole("listitem");
    const link = within(first).getByRole("link");
    expect(link).toHaveAttribute("href", helpUrl);
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noreferrer");
    expect(within(second).queryByRole("link")).not.toBeInTheDocument();
  });

  it("shows 100 folders at first, those with a problem before the others, and goes on from the first new one", async () => {
    const folders = Array.from({ length: 250 }, (_, i) => aFolder({ source: [`F${i}`], dest: [`F${i}`], ...(i === 240 ? { destMissing: 1 } : i === 230 ? { failed: 1 } : {}) }));
    await openResults({ job: { status: "Partial" }, results: { matched: false, folders } });
    const names = () => within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader").map((cell) => cell.firstElementChild!.textContent);
    expect(names()).toHaveLength(100);
    expect(names().slice(0, 4)).toEqual(["F230", "F240", "F0", "F1"]);
    expect(says("The first 100 of 250 folders. Folders with a problem come first.")).toBe(true);
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toHaveLength(200);
    expect(row("F98")).toHaveFocus();
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toHaveLength(250);
    expect(screen.queryByRole("button", { name: "Show more folders" })).not.toBeInTheDocument();
  });

  it("says so when a folder was not compared", async () => {
    await openResults({ job: { status: "Failed" }, results: { matched: null, folders: [aFolder({ sourceCount: null, destFound: null, destMissing: null })] } });
    expect(cells("INBOX")).toEqual(["Not checked", "0"]);
  });

  it("keeps the numbers after the records were deleted, and promises nothing more", async () => {
    const failed: Partial<Migration> = { status: "Partial", dataDeletedAt: "2027-03-27T12:00:00Z" };
    const first = await openResults({ job: failed, results: { matched: null, folders: [], checkedAt: null, logDeletesAt: null } });
    expect(says("The records of this migration were deleted on 27 March 2027.")).toBe(true);
    expect(says("The numbers below stay, but nobody can say any more whether the mailboxes match.")).toBe(true);
    expect(tick()).toBeNull();
    expect(numbers()).toMatchObject({ Copied: "10" });
    expect(says(KEEP)).toBe(true);
    expect(says("The data of this migration was deleted, so it cannot run again. Create a new migration to copy the rest. Start a new migration")).toBe(true);
    expect(screen.queryByRole("button", { name: /Run again|Check and repair/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: /Message log|Download/ })).not.toBeInTheDocument();
    expect(first.asked("GET /audit")).toBe(0);
    first.unmount();
    await openResults({ job: { ...failed, status: "Completed" }, results: { matched: null, folders: [] } });
    expect(says(KEEP)).toBe(false);
    expect(page()).not.toContain("No folder was in the scope");
  });

  it.each<JobStatus>(["Failed", "Partial", "Cancelled", "Completed"])("offers a new run after each end, also without a failure: %s", async (status) => {
    await openResults({ job: { status }, results: { matched: status === "Completed" || null } });
    expect(screen.getByRole("button", { name: "Run again" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Check and repair" })).toBeInTheDocument();
  });

  it.each<[Partial<Migration>, boolean]>([
    [{ mode: "migrate", status: "Partial" }, false], [{ mode: "reconcile", status: "Partial" }, true], [{ mode: "reconcile", status: "Completed" }, false],
  ])("says what Run again will do, by the rule of the server: %j", async (job, goesOn) => {
    await openResults({ job });
    const text = "Copies mail that is new and tries failed messages once more.";
    expect(says(goesOn ? `${text} It goes on with the check and repair.` : text)).toBe(true);
  });

  it("api_new_15_a_failed_rerun_says_why", async () => {
    const { sent } = await openResults({}, { "POST /rerun": () => refusal(409, "INVALID_STATE", "This job is Running.") });
    const button = screen.getByRole("button", { name: "Run again" });
    const address = window.location.href;
    await userEvent.click(button);
    expect(await screen.findByRole("alert")).toHaveTextContent("This job is Running.");
    expect(button.parentElement).toContainElement(screen.getByRole("alert"));
    expect(window.location.href).toBe(address);
    expect(button).toHaveFocus();
    await userEvent.click(button);
    expect(sent()).toHaveLength(2);
  });

  it("has no numbers of the run before while a new one goes on, and reads all again when it ends", async () => {
    let results = someResults();
    const entry = (nr: string, subject: string): AuditEntry => ({
      id: nr, mailboxId: "b1", subject, messageId: null, date: null, sourceFolder: ["INBOX"], destFolder: ["INBOX"], status: "Migrated", sizeBytes: 1, error: null,
    });
    let items = [entry("1", "Old")];
    const { save, status, asked } = await openResults({ job: { storeSubjects: true } }, {
      "GET /results": () => json(200, results),
      "GET /audit": () => json(200, { items, nextAfter: null }),
    });
    expect(says(TRUE)).toBe(true);
    await screen.findByText("Old");
    save({ status: "Running", finishedAt: null });
    status("Running");
    await waitFor(() => expect(asked("GET /audit")).toBe(2));
    expect(page()).not.toContain(TRUE);
    expect(says("This run is still going on. The results are ready when it ends. See how far it is")).toBe(true);
    expect(screen.queryByRole("term")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Run again" })).not.toBeInTheDocument();
    expect(screen.queryByRole("link", { name: /CSV/ })).not.toBeInTheDocument();
    results = someResults({ matched: false });
    items = [entry("1", "Old"), entry("2", "New")];
    save({ status: "Partial", finishedAt: "2026-12-27T12:00:00Z" });
    status("Partial");
    await screen.findByText("New");
    await waitFor(() => expect(says(FALSE)).toBe(true));
    expect(page()).not.toContain(TRUE);
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy ended: some mail may be missing");
  });

  it("says that a paused run is paused", async () => {
    const { asked } = await openResults({ job: { status: "Paused", finishedAt: null } });
    expect(says("This run is paused. The results are ready when it ends. See how far it is")).toBe(true);
    expect(asked("GET /results")).toBe(0);
  });

  it("offers nothing for a job that was cancelled before its first run", async () => {
    const { asked } = await openResults({ job: { status: "Cancelled", startedAt: null, finishedAt: null } });
    expect(says("Nothing was copied. To copy this mail, start a new migration. Start a new migration")).toBe(true);
    expect(screen.queryByRole("button", { name: /Run again|Check and repair/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("link", { name: /^Report/ })).not.toBeInTheDocument(); // the server has none
    expect(asked("GET /results") + asked("GET /audit")).toBe(0);
  });

  it.each<JobStatus>(["Draft", "PreFlight", "AwaitingApproval"])("leads a job that has not run to where it is: %s", async (status) => {
    const { step } = await openStep("results", { ...ready, status });
    expect(step()).not.toBe("results");
  });

  it("shows a status that it does not know as it is", async () => {
    await openResults({ job: { status: "Archived" as JobStatus }, results: { matched: null } });
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Archived");
    expect(document.title).toBe("Archived: alice@example.com - EMaigrator");
  });

  it("names its job in the tab, and starts at its heading", async () => {
    await openResults({ job: { status: "Partial" }, results: { matched: false } });
    expect(document.title).toBe("Needs your decision: alice@example.com - EMaigrator");
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
    expect(screen.getAllByRole("status")[0]).toHaveTextContent(`Copy ended: some mail may be missing. ${FALSE}`);
  });

  it("takes the focus to its heading after the link of the run page", async () => {
    const { step } = await openResults({}, {}, "run");
    await userEvent.click(await screen.findByRole("link", { name: "See the results" }));
    await waitFor(() => expect(says(TRUE)).toBe(true));
    expect(step()).toBe("results");
    expect(screen.getByRole("heading", { level: 2, name: "Copy complete" })).toHaveFocus();
  });

  it("says why it could not be read, and tries again", async () => {
    let isBroken = true;
    await openResults({}, { "GET /results": () => (isBroken ? refusal(500, "INTERNAL", "Something went wrong on the server.") : json(200, someResults())) });
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(screen.queryByRole("status", { name: "Loading the results" })).not.toBeInTheDocument();
    isBroken = false;
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(says(TRUE)).toBe(true));
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus(); // the pressed button is gone
  });

  it("says that a job does not exist", async () => {
    fakeEventSource();
    await openStep("results", {}, { "GET ": () => refusal(404, "NOT_FOUND", "Not found.") });
    // `openStep` answers a call without a step at the address of the job itself.
    expect(await screen.findByRole("alert")).toHaveTextContent("This migration does not exist or belongs to someone else.");
    expect(screen.getByRole("link", { name: "Go to your migrations" })).toHaveAttribute("href", "/");
  });

  it("offers both reports, and says when the records go", async () => {
    await openResults();
    expect(screen.getByRole("link", { name: "Report as a table (CSV)" })).toHaveAttribute("href", `/api/v1/migrations/${id}/report?format=csv`);
    expect(screen.getByRole("link", { name: "Report to print (PDF)" })).toHaveAttribute("href", `/api/v1/migrations/${id}/report?format=pdf`);
    expect(says("The message log and the folder numbers are deleted on 27 March 2027.")).toBe(true);
  });
});
