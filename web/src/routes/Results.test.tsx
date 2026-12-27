import { act, cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AuditEntry, FolderResult, JobStatus, MailboxProgress, Migration, Results } from "../api/types";
import { json, refusal } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { router } from "../app/router";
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
  return {
    ...page,
    /** All in one task. */
    status: (...all: JobStatus[]) => act(() => all.forEach((status) => streams.at(-1)!.send("status", { migrationId: id, status }))),
    cut: () => act(() => streams.at(-1)!.fail(FakeEventSource.CONNECTING)),
    /** What a stream sends first, also when its line is back. */
    snapshot: (status: JobStatus) =>
      act(() => streams.at(-1)!.send("snapshot", { migrations: [{ id, status, mode: "migrate", cancelling: false, progress: aProgress() }] })),
  };
}

/** The text of the smallest element that has it, also when a link is in it. */
const says = (text: string) => screen.queryAllByText((_, element) => element?.textContent === text && !element.matches("[role=status]")).length > 0;
const page = () => document.querySelector("main")!.textContent;
/** The icon, as a person sees it. */
const tick = () => document.querySelector("svg[data-verdict]")?.parentElement?.querySelector("svg.lucide-check") ?? null;
/** The state of the job, which stands beside the heading. */
const chip = (text: string) => within(screen.getByRole("heading", { level: 2 }).parentElement!).queryByText(text);
const numbers = () => Object.fromEntries(screen.getAllByRole("term").map((term) => [term.textContent, term.nextElementSibling!.textContent]));
const row = (folder: string) => within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader").find((cell) => cell.firstElementChild!.textContent === folder)!.closest("tr")!;
/** What stands below the name of a folder on a phone. */
const phone = (folder: string) => row(folder).querySelector("th > div")!.textContent;
const cells = (folder: string) => within(row(folder)).getAllByRole("cell").map((cell) => cell.textContent);
/** The text of a list or a paragraph in the box with the verdict. */
const box = () => document.querySelector("svg[data-verdict]")!.parentElement!;
const points = () => [...box().querySelectorAll("li")].map((item) => item.textContent);
const section = (heading: string) => screen.getByRole("heading", { name: heading }).closest("section")!;
const isFilled = (element: HTMLElement) => element.classList.contains("bg-primary");
const newJob = (within_: HTMLElement) => within(within_).getByRole("link", { name: "Start a new migration" });
const KEEP = "Keep the old mailbox for now. See what to do next";
const TRUE = "Every message that this migration covers is at the destination.";
const FALSE = "The two mailboxes do not match yet.";
const NULL = "Not checked: not every folder was compared.";
const SHORT = "Copy ended: some mail may be missing";
const changed = anExplained({ code: "SOURCE_CHANGED", detail: "engine:source-changed", diagnosis: "New mail arrived.", suggestion: "Run it again." });
const lost = anExplained({ code: "MISSING_AT_DESTINATION", detail: "engine:missing-at-destination", diagnosis: "Not found.", suggestion: "Use Check and repair." });
const denied = anExplained({ code: "IMAP_AUTH_FAILED", detail: "imap:auth-failed", diagnosis: "The mail server refused the sign-in.", suggestion: "Check the username and the password." });
const tooLarge = (count: number, code = "GRAPH_MESSAGE_TOO_LARGE") => ({ error: anExplained({ code, detail: code }), count });
const noSecret = { ...ready.connections!, from: { ...ready.connections!.from!, hasSecret: false } };

const refused = anExplained({ code: "FOLDER_REFUSED", detail: "imap:command-no", diagnosis: "The server refused the folder.", suggestion: "Ask for access." });
const closed = (name: string[]): FolderResult => aFolder({ source: name, dest: name, total: 0, migrated: 0, sourceCount: null, destFound: null, destMissing: null, error: refused });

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
    await openResults({ job: { status: "Partial" }, results: { matched: false }, boxes: [{ ...done, status: "Partial", error: changed }] });
    expect(says("New mail arrived. Run it again.")).toBe(true);
    expect(page().split("New mail arrived.")).toHaveLength(2);
  });

  it("says what is missing and what failed, and how to get it", async () => {
    const folders = [aFolder({ destFound: 7, destMissing: 2, failed: 1 }), aFolder({ source: ["Sent"], dest: ["Sent"], destMissing: 1 })];
    await openResults({
      job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: lost }],
      results: { matched: false, folders, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 } },
    });
    expect(says("1 message could not be copied.")).toBe(true);
    expect(says("3 messages were copied and are not at the destination any more. Check and repair copies them again.")).toBe(true);
    expect(page()).not.toContain("Not found.");
    expect(says("Copied and Already there also count the 3 messages that are missing at the destination now.")).toBe(true);
    expect(says("Every message and what became of it. This migration does not store subjects, so the log shows the ID of each message. 3 of the copied messages are not at the destination any more. The log cannot tell which. The table Folders shows in which folders they are missing.")).toBe(true);
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Run it again" })).toHaveFocus();
    // Only this one brings them back.
    const [first, second] = within(section("Run it again")).getAllByRole("button").filter(({ textContent }) => /^(Run again|Check and repair)$/.test(textContent));
    expect([first.textContent, isFilled(first), second.textContent, isFilled(second)]).toEqual(["Check and repair", true, "Run again", false]);
    expect(first).toHaveAccessibleDescription("Recommended now. Use this when mail is missing in the new mailbox. It compares both mailboxes and copies what is missing.");
    expect(second).toHaveAccessibleDescription(/^Use this for new mail/);
  });

  it("a_refused_folder_is_named_with_its_reason", async () => {
    await openResults({
      job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: refused }],
      results: { matched: null, folders: [aFolder(), closed(["Shared", "Team"])] },
    });
    expect(says("Not complete: the folder Shared › Team could not be read at the source.")).toBe(true);
    expect(tick()).toBeNull();
    // First, with the reason in the place of the three numbers. The mailbox does not say it once more.
    expect(within(screen.getByRole("region", { name: "Folders" })).getAllByRole("row")[1]).toBe(row("Shared › Team"));
    expect(cells("Shared › Team")).toEqual(["The server refused the folder.Ask for access.Technical details", "0"]);
    expect(phone("Shared › Team")).toBe("The server refused the folder.Ask for access.Technical details");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(cells("INBOX")).toEqual(["10", "10", "0", "0"]);
    expect(screen.queryByRole("heading", { name: "What went wrong" })).not.toBeInTheDocument();
  });

  it("a_refused_folder_is_named_with_its_reason: many, and in a batch with their mailbox", async () => {
    const first = await openResults({ job: { status: "Partial" }, results: { matched: null, folders: ["A", "B", "C", "D", "E"].map((name) => closed([name])) } });
    expect(says("Not complete: these folders could not be read at the source: A, B, C and 2 more.")).toBe(true);
    first.unmount();
    await openResults({
      job: { ...batch, status: "Partial" }, boxes: [done, other],
      results: { matched: null, folders: [closed(["INBOX"]), { ...closed(["INBOX"]), mailboxId: "b2" }] },
    });
    expect(says("Not complete: these folders could not be read at the source: INBOX (a@old.com), INBOX (b@old.com).")).toBe(true);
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
    const refusal = await openResults({ job: { status: "Failed" }, results: { matched: null, checkedAt, folders: [aFolder({ error: refused })] } });
    expect(page()).not.toContain("were compared on");
    refusal.unmount();
    await openResults({ job: { dataDeletedAt: checkedAt }, results: { matched: null, checkedAt, folders } });
    expect(page()).not.toContain("were compared on");
  });

  it("a_job_without_a_folder_says_so", async () => {
    await openResults({ results: { matched: null, folders: [], checkedAt: null } });
    expect(says("No folder was in the scope of this migration.")).toBe(true);
    // Another run would copy nothing either.
    expect(says("Keep the old mailbox for now. To copy mail, choose other folders in a new migration. Start a new migration")).toBe(true);
    expect(screen.queryByRole("button", { name: /Run again|Check and repair/ })).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Nothing was copied");
    expect(chip("Complete")).not.toBeInTheDocument();
    expect(document.title).toBe("Nothing was copied: alice@example.com - EMaigrator");
    expect(screen.queryByRole("region", { name: "Folders" })).not.toBeInTheDocument();
  });

  it("a_renamed_folder_shows_its_new_name", async () => {
    await openResults({ results: { folders: [aFolder({ source: ["Projects", "a:b"], dest: ["Projects", "a_b"] }), aFolder()] } });
    expect(row("Projects › a:b")).toHaveTextContent("copied to Projects › a_b");
    expect(row("INBOX")).not.toHaveTextContent("copied to");
  });

  it("a_renamed_folder_shows_its_new_name: not when nothing was copied from it, and also when it moved into another", async () => {
    const none = { total: 0, migrated: 0 };
    await openResults({ results: { folders: [
      aFolder({ source: ["a:b"], dest: ["a_b"], ...none }), aFolder({ source: ["c:d"], dest: ["c_d"], ...none, skipped: 1 }),
      aFolder({ source: ["Old"], dest: ["Old", "Mail"] }),
    ] } });
    expect(row("a:b")).not.toHaveTextContent("copied to");
    expect(row("c:d")).toHaveTextContent("copied to c_d");
    expect(row("Old")).toHaveTextContent("copied to Old › Mail");
  });

  it("keeps each level of a folder name together, whatever its script is", async () => {
    await openResults({ results: { folders: [aFolder({ source: ["الأرشيف", "<img src=x>"], dest: ["الأرشيف", "_img src=x_"] })] } });
    const levels = [...row("الأرشيف › <img src=x>").querySelectorAll("bdi")].map(({ textContent }) => textContent);
    expect(levels).toEqual(["الأرشيف", "<img src=x>", "الأرشيف", "_img src=x_"]);
  });

  it("explains the columns only when a folder has a missing or a failed message", async () => {
    for (const [change, isThere] of [[{}, false], [{ destMissing: 1 }, true], [{ failed: 1 }, true], [{ sourceCount: 12 }, false]] as const) {
      await openResults({ results: { matched: false, folders: [aFolder(change)] } });
      expect(page().includes("Missing at destination: messages that were copied"), JSON.stringify(change)).toBe(isThere);
      cleanup();
    }
  });

  it("explains a higher number at the source only after new mail", async () => {
    const NOTE = "In source now can be higher than Found at destination: it also counts mail that arrived or was moved there after this run had listed the folder.";
    for (const [error, folder, isThere] of [[changed, aFolder({ sourceCount: 12 }), true], [lost, aFolder({ destMissing: 1 }), false], [null, aFolder(), false], [changed, closed(["Team"]), false]] as const) {
      await openResults({ results: { matched: false, folders: [folder] }, boxes: [{ ...done, error }] });
      expect(says(NOTE), `${error?.code} ${folder.source[0]}`).toBe(isThere);
      cleanup();
    }
  });

  it("shows the numbers of a folder under their names, also on a phone", async () => {
    await openResults({ job: { status: "Partial" }, results: { matched: false, folders: [aFolder({ sourceCount: 9, destFound: 6, destMissing: 2, failed: 1 })] } });
    const table = screen.getByRole("region", { name: "Folders" });
    expect(within(table).getAllByRole("columnheader").map((head) => head.textContent)).toEqual(["Folder", "In source now", "Found at destination", "Missing at destination", "Failed"]);
    expect(cells("INBOX")).toEqual(["9", "6", "2", "1"]);
    expect(phone("INBOX")).toBe("9 in source now, 6 found at destination2 missing at destination1 failed");
    expect(says("Missing at destination: messages that were copied and are not there any more. Messages that could not be copied are under Failed.")).toBe(true);
  });

  it("shows the four numbers of the run, and how long it took", async () => {
    await openResults({ results: { counts: { total: 3201, migrated: 3180, skipped: 18, failed: 3 } } });
    expect(numbers()).toEqual({ Copied: "3,180", "Already there": "18", Failed: "3", Total: "3,201" });
    expect(page()).toContain(", took 12 min 34 s");
    expect(page()).not.toContain("did not finish");
  });

  it("leaves the total out when a mailbox did not end, and counts those that never began", async () => {
    const never = (nr: number) => ({ ...other, id: `n${nr}`, source: `n${nr}@old.com`, status: "Cancelled" as const, startedAt: null });
    await openResults({
      job: { ...batch, status: "Cancelled", mailboxCount: 4 }, boxes: [{ ...done, status: "Cancelled" }, never(1), never(2), never(3)],
      results: { matched: null, counts: { total: 9, migrated: 4, skipped: 0, failed: 0 } },
    });
    expect(numbers()).toEqual({ Copied: "4", "Already there": "0", Failed: "0" });
    expect(says("This run did not finish, so these numbers may not hold every message. They can also hold messages of an earlier run that this run did not look at.")).toBe(true);
    expect(points()).toEqual(["3 mailboxes were not started in this run: n1@old.com, n2@old.com, n3@old.com. See each mailbox"]);
    expect(within(box()).getByRole("link", { name: "See each mailbox" })).toHaveAttribute("href", `/migrations/${id}/run`);
    expect(says("Keep the old mailboxes for now. See what to do next")).toBe(true);
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [done, { ...other, status: "Failed" }], results: { matched: null } });
    expect(numbers()).not.toHaveProperty("Total");
  });

  it("says how many messages got their attachments in a check and repair", async () => {
    const progress = aProgress({ reconcile: { foldersDone: 1, folderTotal: 1, copied: 1, backfilled: 2, skipped: 3 } });
    await openResults({ job: { mode: "reconcile", progress } });
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Check and repair complete");
    expect(says("2 messages that were already there got their missing attachments.")).toBe(true);
  });

  it("shows why each mailbox did not end well, once for each reason", async () => {
    const boxes = ["a", "b", "c", "d", "e"].map((name) => ({ ...done, id: name, source: `${name}@old.com`, status: "Failed" as const, error: denied }));
    await openResults({ job: { ...batch, status: "Failed", mailboxCount: 5 }, boxes, results: { matched: null, folders: [] } });
    const list = screen.getByRole("heading", { name: "What went wrong" }).parentElement!;
    expect(within(list).getAllByRole("listitem")).toHaveLength(1);
    expect(list).toHaveTextContent("a@old.com, b@old.com, c@old.com and 2 more");
    expect(list).toHaveTextContent("The mail server refused the sign-in.Check the username and the password.");
    expect(points()).toEqual(["a@old.com, b@old.com, c@old.com and 2 more: The mail server refused the sign-in."]);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument(); // it is no news
    // First why, then what to do.
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "What went wrong" })).toHaveFocus();
  });

  it("f3_failure_shows_what_happened_and_what_to_do", async () => {
    await openResults({ job: { status: "Partial" }, results: { matched: false, failures: [{ error: anExplained(), count: 12 }] } });
    const list = screen.getByRole("heading", { name: "Why messages failed" }).closest("section")!;
    expect(list).toHaveTextContent("12 messages: The message is too large.Copy it by hand.");
    expect(list.textContent.split("The message is too large.")).toHaveLength(2);
    expect(list).not.toHaveTextContent("MESSAGE_TOO_LARGE");
    await userEvent.click(within(list).getByRole("button", { name: "Technical details" }));
    expect(list).toHaveTextContent("MESSAGE_TOO_LARGE graph:413");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument(); // it is no news
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Why messages failed" })).toHaveFocus();
  });

  it("f12_failure_links_to_its_help_page", async () => {
    const helpUrl = "https://emaigrator.com/docs/errors/";
    await openResults({
      job: { status: "Partial" },
      results: { matched: false, failures: [{ error: anExplained({ helpUrl }), count: 2 }, { error: anExplained({ detail: "graph:400" }), count: 1 }] },
    });
    const [first, second] = within(screen.getByRole("heading", { name: "Why messages failed" }).closest("section")!).getAllByRole("listitem");
    const link = within(first).getByRole("link");
    expect(link).toHaveAttribute("href", helpUrl);
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noreferrer");
    expect(within(second).queryByRole("link")).not.toBeInTheDocument();
    cleanup();
    await openResults({ results: { matched: null, folders: [{ ...closed(["Team"]), error: { ...refused, helpUrl } }] } });
    for (const guide of within(row("Team")).getAllByRole("link")) expect(guide).toHaveAttribute("href", helpUrl);
  });

  it("shows 10 folders at first when none has a problem, then 100 more at a time", async () => {
    const folders = Array.from({ length: 115 }, (_, i) => aFolder({ source: [`F${i}`], dest: [`F${i}`] }));
    await openResults({ results: { folders } });
    const names = () => within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader");
    expect(names()).toHaveLength(10);
    expect(says("The first 10 of 115 folders.")).toBe(true);
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toHaveLength(110);
    expect(row("F10")).toHaveFocus();
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toHaveLength(115);
  });

  it("shows 100 folders at first, those with a problem before the others, and goes on from the first new one", async () => {
    const folders = Array.from({ length: 250 }, (_, i) => aFolder({ source: [`F${i}`], dest: [`F${i}`], ...(i === 240 ? { destMissing: 1 } : i === 230 ? { failed: 1 } : i === 245 ? { sourceCount: null } : {}) }));
    await openResults({ job: { status: "Partial" }, results: { matched: false, folders } });
    const names = () => within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader").map((cell) => cell.firstElementChild!.textContent);
    expect(names()).toHaveLength(100);
    expect(names().slice(0, 4)).toEqual(["F230", "F240", "F245", "F0"]);
    expect(says("The first 100 of 250 folders. Folders with a problem come first.")).toBe(true);
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toHaveLength(200);
    expect(row("F97")).toHaveFocus();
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
    expect(says("The numbers below stay, but this page can no longer tell whether the mailboxes match. The mail itself was not touched.")).toBe(true);
    expect(tick()).toBeNull();
    expect(numbers()).toMatchObject({ Copied: "10" });
    expect(says(KEEP)).toBe(true);
    expect(says("The data of this migration was deleted, so it cannot run again. Start a new migration for the same mailboxes. Mail that is already there is found and not copied twice.")).toBe(true);
    expect(isFilled(newJob(section("Check again")))).toBe(true);
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Check again" })).toHaveFocus();
    expect(screen.queryByRole("button", { name: /Run again|Check and repair/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: /Message log|Download/ })).not.toBeInTheDocument();
    expect(first.asked("GET /audit")).toBe(0);
    first.unmount();
    await openResults({ job: { ...failed, status: "Completed" }, results: { matched: null, folders: [] } });
    expect(says(KEEP)).toBe(false);
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy complete");
    expect(isFilled(newJob(section("Copy more mail")))).toBe(false); // nothing is open
    expect(page()).not.toContain("Before you delete"); // there is no report any more
    expect(page()).not.toContain("No folder was in the scope");
  });

  it("still says what was wrong after the records were deleted, without an advice that is not possible any more", async () => {
    const deleted: Partial<Migration> = { status: "Completed", dataDeletedAt: "2027-03-27T12:00:00Z" };
    for (const error of [changed, lost]) {
      await openResults({ job: deleted, boxes: [{ ...done, error }], results: { matched: null, folders: [], checkedAt: null } });
      expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent(SHORT);
      expect(says(KEEP)).toBe(true);
      expect(screen.getByRole("heading", { name: "What went wrong" }).parentElement).toHaveTextContent(error.diagnosis);
      expect(page()).not.toMatch(/Run it again|Use Check and repair/);
      cleanup();
    }
  });

  it("gives no advice that needs a new run when each mailbox needs its password again", async () => {
    const boxes = [{ ...done, status: "Partial" as const, error: changed }, other];
    const folders = [aFolder({ destMissing: 2 }), aFolder({ mailboxId: "b2" }), closed(["Team"])];
    await openResults({ job: { ...batch, status: "Partial", connections: noSecret }, boxes, results: { matched: false, folders, failures: [{ error: lost, count: 1 }] } });
    expect(says("a@old.com: New mail arrived.")).toBe(true);
    expect(says("2 messages were copied and are not at the destination any more.")).toBe(true);
    expect(page()).not.toMatch(/New mail arrived\. Run|Ask for access|Use Check and repair|Check and repair copies/);
    expect(screen.getAllByText(/This one needs a password for each mailbox/)).toHaveLength(1);
  });

  it("shows no result of an older run after its line was cut during a whole run", async () => {
    let answer = () => json(200, someResults());
    const ways: [JobStatus, () => Response, string][] = [
      ["Partial", () => json(200, someResults({ matched: false })), FALSE],
      ["Completed", () => json(200, someResults({ matched: false, counts: { total: 11, migrated: 11, skipped: 0, failed: 0 } })), FALSE],
      ["Completed", () => refusal(500, "INTERNAL", "Something went wrong on the server."), "Something went wrong on the server."],
    ];
    for (const [status, next, text] of ways) {
      answer = () => json(200, someResults());
      const { save, snapshot } = await openResults({}, { "GET /results": () => answer() });
      snapshot("Completed");
      await waitFor(() => expect(tick()).not.toBeNull());
      save({ status, finishedAt: "2026-12-27T12:00:00Z" });
      answer = next;
      snapshot(status);
      await waitFor(() => expect(page()).toContain(text));
      expect(tick(), text).toBeNull();
      expect(page()).not.toContain(TRUE);
      if (text !== FALSE) expect(screen.queryByRole("term")).not.toBeInTheDocument();
      cleanup();
    }
  });

  it("asks for the job until it gets it after its line was cut", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let isBroken = false;
    let job: Partial<Migration> = { ...ended };
    let matched = true;
    const { snapshot } = await openResults({}, {
      "GET ": () => (isBroken ? refusal(500, "INTERNAL", "No.") : json(200, aMigration(job))),
      "GET /results": () => json(200, someResults({ matched })),
    });
    isBroken = true;
    snapshot("Completed");
    await act(() => vi.advanceTimersByTimeAsync(100));
    [isBroken, job, matched] = [false, { ...ended, finishedAt: "2026-12-27T12:00:00Z" }, false];
    await act(() => vi.advanceTimersByTimeAsync(6000));
    expect(tick()).toBeNull();
    expect(says(FALSE)).toBe(true);
  });

  it("shows no result of an older run when only events tell of a whole run", async () => {
    // It began and ended between two looks of the server, or the line stood still and gave both at once.
    for (const told of [["Completed"], ["Running", "Completed"]] as JobStatus[][]) {
      let matched = true;
      const { save, snapshot, status } = await openResults({}, { "GET /results": () => json(200, someResults({ matched })) });
      snapshot("Completed");
      await waitFor(() => expect(tick()).not.toBeNull());
      save({ finishedAt: "2026-12-27T12:00:00Z" });
      matched = false;
      status(...told);
      await waitFor(() => expect(says(FALSE)).toBe(true));
      expect(tick()).toBeNull();
      cleanup();
    }
  });

  it("does not give the result of an older run to a run that ended while it was read", async () => {
    let answer = () => {};
    let reads = 0;
    let job: Partial<Migration> = ended;
    let matched = true;
    const { asked } = await openResults({}, {
      "GET ": () => (++reads === 2 ? new Promise((resolve) => { answer = () => resolve(json(200, aMigration(job))); }) : json(200, aMigration(job))),
      "GET /results": () => json(200, someResults({ matched })),
    });
    await waitFor(() => expect(reads).toBe(2));
    await act(async () => {});
    [job, matched] = [{ ...ended, finishedAt: "2026-12-27T12:00:00Z" }, false];
    answer();
    await waitFor(() => expect(says(FALSE)).toBe(true));
    expect(tick()).toBeNull();
    expect(asked("GET /results")).toBe(1);
  });

  it.each([["cut", true], ["closed in a hidden tab", false]])("shows no result after its line was away until it has read the job: %s", async (_, isCut) => {
    let answer: (() => void) | null = null;
    let isSlow = false;
    const limit = vi.spyOn(AbortSignal, "timeout");
    const { cut, snapshot, asked } = await openResults({}, {
      "GET ": () => (isSlow ? new Promise((resolve) => { answer = () => resolve(json(200, aMigration(ended))); }) : json(200, aMigration(ended))),
    });
    snapshot("Completed");
    await waitFor(() => expect(tick()).not.toBeNull());
    isSlow = true;
    limit.mockClear();
    if (isCut) cut();
    expect(tick()).not.toBeNull(); // and the page says that it may be out of date
    snapshot("Completed");
    await waitFor(() => expect(answer).not.toBeNull());
    expect(limit).toHaveBeenCalledWith(10_000);
    expect(tick()).toBeNull();
    expect(screen.queryByRole("term")).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy ended");
    const before = asked("GET /results");
    answer!();
    await waitFor(() => expect(tick()).not.toBeNull());
    expect(asked("GET /results")).toBe(before); // nothing new, so nothing is read again
  });

  it("still says that nothing was copied after the records were deleted", async () => {
    await openResults({ job: { dataDeletedAt: "2027-03-27T12:00:00Z" }, results: { matched: null, folders: [], checkedAt: null, counts: { total: 0, migrated: 0, skipped: 0, failed: 0 } } });
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Nothing was copied");
    expect(chip("Complete")).not.toBeInTheDocument();
    expect(page()).toContain("Keep the old mailbox for now.");
  });

  it("does not call a run complete that left something open", async () => {
    const first = await openResults({ boxes: [{ ...done, error: changed }], results: { matched: false } });
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent(SHORT);
    expect(chip("Complete")).not.toBeInTheDocument();
    expect(document.title).toBe("Needs your decision: alice@example.com - EMaigrator");
    expect(says(KEEP)).toBe(true);
    first.unmount();
    await openResults({ results: { matched: false } }); // no mailbox says why
    expect(says(KEEP)).toBe(true);
    cleanup();
    await openResults();
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy complete");
    expect(chip("Complete")).toBeInTheDocument();
    expect(page()).toContain("because only mail was copied.");
    expect(says(KEEP)).toBe(false);
  });

  it("says nothing good before the result is known, or when it cannot be read", async () => {
    const heading = () => screen.getByRole("heading", { level: 2 }).textContent;
    for (const [mode, what] of [["migrate", "Copy"], ["reconcile", "Check and repair"]] as const) {
      let answer: (result: Response) => void = () => {};
      await openResults({ job: { mode } }, { "GET /results": () => new Promise((resolve) => { answer = resolve; }) });
      const isUnknown = () => {
        expect(heading()).toBe(`${what} ended`);
        expect(chip("Complete")).not.toBeInTheDocument();
        expect(document.title).toBe(`${what} ended: alice@example.com - EMaigrator`);
      };
      isUnknown();
      answer(refusal(500, "INTERNAL", "Something went wrong on the server."));
      const again = await screen.findByRole("button", { name: "Try again" });
      isUnknown();
      await userEvent.click(again);
      isUnknown();
      answer(json(200, someResults()));
      await waitFor(() => expect(heading()).toBe(`${what} complete`));
      expect(chip("Complete")).toBeInTheDocument();
      expect(document.title).toBe("Complete: alice@example.com - EMaigrator");
      cleanup();
    }
  });

  it("fills the button that helps, and none when nothing is open", async () => {
    const ways: [Partial<Migration>, Partial<Results>, string | null][] = [
      [{}, { matched: false }, "Run again"],
      [{}, { matched: null }, "Run again"],
      [{ status: "Partial" }, { matched: false }, "Run again"],
      [{}, { matched: false, folders: [aFolder({ destMissing: 1 })] }, "Check and repair"],
      [{}, {}, null],
      [{ status: "Cancelled" }, {}, null], // the cancel came too late
    ];
    for (const [job, results, name] of ways) {
      await openResults({ job, results });
      const filled = ["Run again", "Check and repair"].filter((label) => screen.getByRole("button", { name: label }).classList.contains("bg-primary"));
      expect(filled, JSON.stringify([job, results])).toEqual(name ? [name] : []);
      cleanup();
    }
  });

  it("says that only a part of the mail was to be copied, after each end", async () => {
    const PART = "This migration was set to copy only a part of the mail. This page says nothing about the rest. Check it before you delete the old mailbox.";
    for (const matched of [true, false, null]) {
      await openResults({
        job: { since: "2024-01-01T00:00:00Z", before: "2026-07-01T00:00:00Z", includeFolders: [["INBOX"], ["Projects", "2024"]], excludeFolders: [["Archive"]] },
        results: { matched },
      });
      for (const text of [PART, "Only mail since 1 January 2024", "Only mail before 1 July 2026", "Only these folders: INBOX, Projects/2024", "Not these folders: Archive"]) {
        expect(says(text), text).toBe(true);
      }
      cleanup();
    }
    await openResults({ job: { before: "2026-07-01T00:00:00Z" } });
    expect(says(PART)).toBe(true);
    cleanup();
    await openResults();
    expect(says(PART)).toBe(false);
  });

  it("says in the log that a message is there only when the check found every copy", async () => {
    const entry = { id: "1", mailboxId: "b1", subject: null, messageId: "m@x", date: null, sourceFolder: ["INBOX"], destFolder: ["INBOX"], status: "Migrated", sizeBytes: 1, error: null };
    const log = { "GET /audit": () => json(200, { items: [entry], nextAfter: null }) };
    const without = aFolder({ sourceCount: null, destFound: null, destMissing: null });
    const ways: [Partial<Results>, Answers, string][] = [
      [{}, {}, "At the destination"],
      [{ matched: false, folders: [aFolder({ destMissing: 1, destFound: 9 })] }, {}, "Copied"],
      [{ matched: null, folders: [without] }, {}, "Copied"], // a run that failed at the sign-in
      [{ matched: null }, {}, "Copied"], // a mailbox that did not begin
      [{ folders: [aFolder({ sourceCount: 8, destFound: 8 })] }, {}, "Copied"], // two were deleted at both ends
      [{}, { "GET /results": () => refusal(500, "INTERNAL", "No.") }, "Copied"],
    ];
    for (const [results, answers, text] of ways) {
      await openResults({ results }, { ...log, ...answers });
      const table = await screen.findByRole("region", { name: "Message log" });
      expect(within(table).getAllByRole("cell")[0], JSON.stringify(results)).toHaveTextContent(new RegExp(`^${text}$`));
      cleanup();
    }
  });

  it("leads from a batch to each of its mailboxes, and names them everywhere", async () => {
    const entry = { id: "1", mailboxId: "b2", subject: null, messageId: "m@x", date: null, sourceFolder: ["INBOX"], destFolder: ["INBOX"], status: "Migrated", sizeBytes: 1, error: null };
    const warn = vi.spyOn(console, "error").mockImplementation(() => {});
    const first = await openResults(
      { job: { ...batch, status: "Partial" }, boxes: [done, other], results: { matched: false, folders: [aFolder(), aFolder({ mailboxId: "b2" })] } },
      { "GET /audit": () => json(200, { items: [entry], nextAfter: null }) },
    );
    expect(says("Not every mailbox matches yet.")).toBe(true);
    expect(screen.getByRole("link", { name: "See each mailbox" })).toHaveAttribute("href", `/migrations/${id}/run`);
    expect(within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader")[1]).toHaveTextContent("b@old.com");
    expect(await screen.findByRole("region", { name: "Message log" })).toHaveTextContent("b@old.com");
    expect(warn).not.toHaveBeenCalled(); // two folders with one name
    first.unmount();
    const one = await openResults();
    expect(screen.queryByRole("link", { name: "See each mailbox" })).not.toBeInTheDocument();
    one.unmount();
    await openResults({ job: { ...batch, status: "Running", finishedAt: null }, boxes: [done, other] });
    expect(screen.queryByRole("link", { name: "See each mailbox" })).not.toBeInTheDocument();
  });

  it("names the mailboxes from which nothing was copied, also below a tick", async () => {
    const more = ["b", "c", "d", "e", "f"].map((name) => ({ ...done, id: name, source: `${name}@old.com` }));
    const text = (names: string, one = false) => (one ? `Nothing was copied from ${names}. This migration covers none of its folders. Do not delete this mailbox before you have checked it.`
      : `Nothing was copied from 5 mailboxes: ${names}. This migration covers none of their folders. Do not delete these mailboxes before you have checked them.`);
    await openResults({ job: batch, boxes: [done, more[0]] });
    expect(tick()).not.toBeNull();
    expect(says(text("b@old.com", true))).toBe(true);
    const bold = screen.getByText("Nothing was copied from b@old.com.");
    expect(bold.tagName).toBe("STRONG");
    expect(bold.closest("div")!.querySelector("svg.lucide-triangle-alert")).not.toBeNull();
    cleanup();
    await openResults({ job: { ...batch, mailboxCount: 6 }, boxes: [done, ...more] });
    expect(says(text("b@old.com, c@old.com, d@old.com and 2 more"))).toBe(true);
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [done, { ...other, status: "Failed" }], results: { matched: null } });
    expect(page()).not.toContain("Nothing was copied from");
    cleanup();
    // The box says already that they have to stay.
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [done, more[0]], results: { matched: false } });
    expect(says("Nothing was copied from b@old.com. This migration covers none of its folders.")).toBe(true);
    expect(page()).not.toContain("Do not delete this mailbox");
  });

  it("shows how the job is now after a refused start", async () => {
    const { asked } = await openResults({}, {
      "POST /rerun": (save) => {
        save({ dataDeletedAt: "2027-03-27T12:00:00Z" });
        return refusal(409, "DATA_DELETED", "The data of this migration was deleted.");
      },
    });
    const before = asked("GET /results");
    await userEvent.click(screen.getByRole("button", { name: "Run again" }));
    expect(await screen.findByRole("heading", { name: "Copy more mail" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Run again|Check and repair/ })).not.toBeInTheDocument();
    expect(screen.getAllByRole("link", { name: "Start a new migration" })).toHaveLength(1);
    expect(asked("GET /results")).toBe(before + 1);
  });

  it("leaves out only the errors that stand somewhere else", async () => {
    await openResults({
      job: { ...batch, status: "Partial" }, boxes: [{ ...done, error: refused }, { ...other, status: "Failed", error: refused }],
      results: { matched: null, folders: [closed(["Team"])] },
    });
    const list = screen.getByRole("heading", { name: "What went wrong" }).parentElement!;
    expect(list).toHaveTextContent("b@old.com");
    expect(list).not.toHaveTextContent("a@old.com");
  });

  it("names new mail also when not every folder was compared", async () => {
    await openResults({ job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: changed }], results: { matched: null, checkedAt: null } });
    expect(says("New mail arrived. Run it again.")).toBe(true);
  });

  it("does not speak of the scope when a run failed before it saw a folder", async () => {
    await openResults({ job: { status: "Failed" }, boxes: [{ ...done, status: "Failed" }], results: { matched: null, folders: [] } });
    expect(says(NULL)).toBe(true);
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy failed");
    expect(screen.getByRole("button", { name: "Run again" })).toHaveClass("bg-primary");
  });

  it("knows that the passwords went when the run ended on this page", async () => {
    const { save, status } = await openResults({ job: { ...batch, status: "Running", finishedAt: null }, boxes: [done, other] });
    save({ status: "Partial", finishedAt: "2026-12-27T12:00:00Z", connections: noSecret });
    status("Partial");
    expect(await screen.findByText(/This one needs a password for each mailbox/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Run again|Check and repair/ })).not.toBeInTheDocument();
  });

  it("starts anew for another job", async () => {
    await openResults();
    expect(tick()).not.toBeNull();
    await act(() => router.navigate("/migrations/another/results"));
    expect(page()).not.toContain(TRUE);
    expect(screen.queryByRole("term")).not.toBeInTheDocument();
  });

  it("shows no result when the job runs again at the moment of the reading", async () => {
    let reads = 0;
    await openResults({}, { "GET ": () => json(200, aMigration({ ...ended, ...(++reads > 1 ? { status: "Running", finishedAt: null } : {}) })) });
    expect(tick()).toBeNull();
    expect(screen.queryByRole("term")).not.toBeInTheDocument();
  });

  it.each<JobStatus>(["Failed", "Partial", "Cancelled", "Completed"])("offers a new run after each end, also without a failure: %s", async (status) => {
    await openResults({ job: { status }, results: { matched: status === "Completed" || null } });
    expect(screen.getByRole("button", { name: "Run again" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Check and repair" })).toBeInTheDocument();
  });

  it.each<[Partial<Migration>, boolean]>([
    [{ mode: "migrate", status: "Partial" }, false], [{ mode: "reconcile", status: "Partial" }, true], [{ mode: "reconcile", status: "Completed" }, false],
  ])("says what Run again will do, by the rule of the server: %j", async (job, goesOn) => {
    await openResults({ job, results: { matched: false } });
    const text = "Recommended now. Use this for new mail and for messages that failed. It copies mail that is new and tries failed messages once more.";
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

  it("says beside the heading what goes on", async () => {
    const going: Partial<Migration> = { status: "Running", finishedAt: null };
    const first = await openResults({ job: { ...going, mode: "reconcile" } });
    expect(chip("Checking")).toBeInTheDocument();
    first.unmount();
    await openResults({ job: { ...going, cancelling: true } });
    expect(chip("Cancelling")).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy is being cancelled");
  });

  it("says that a paused run is paused", async () => {
    const { asked } = await openResults({ job: { status: "Paused", finishedAt: null } });
    expect(says("This run is paused. The results are ready when it ends. See how far it is")).toBe(true);
    expect(asked("GET /results")).toBe(0);
  });

  it("offers nothing for a job that was cancelled before its first run", async () => {
    const { asked } = await openResults({ job: { status: "Cancelled", startedAt: null, finishedAt: null } });
    expect(says("Nothing was copied. Keep the old mailbox.")).toBe(true);
    expect(isFilled(newJob(document.querySelector("main")!))).toBe(true);
    expect(page()).not.toContain("Ended on");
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
    expect(screen.getByRole("heading", { name: "Download the report" }).compareDocumentPosition(screen.getByRole("heading", { name: "Message log" }))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.getByRole("link", { name: "Report as a table (CSV)" })).toHaveAttribute("href", `/api/v1/migrations/${id}/report?format=csv`);
    expect(screen.getByRole("link", { name: "Report to print (PDF)" })).toHaveAttribute("href", `/api/v1/migrations/${id}/report?format=pdf`);
    expect(says("The message log and the folder numbers are deleted on 27 March 2027.")).toBe(true);
  });

  it("says what to do before the old mailbox goes, with the button that is there", async () => {
    const text = (old: string, its: string, mail: string) =>
      `Before you delete the ${old}: save ${its} contacts, calendars and mail rules, because only mail was copied.${mail} Then download the report as your proof.`;
    const AGAIN = " If new mail has arrived there since, choose Run again first.";
    await openResults();
    expect(says(text("old mailbox", "its", AGAIN))).toBe(true);
    await userEvent.click(within(box()).getByRole("link", { name: "download the report" }));
    expect(screen.getByRole("heading", { name: "Download the report" })).toHaveFocus();
    cleanup();
    await openResults({ job: batch, boxes: [done, other] });
    expect(says(text("old mailboxes", "their", AGAIN))).toBe(true);
    cleanup();
    await openResults({ job: { ...batch, connections: noSecret }, boxes: [done, other] });
    expect(says(text("old mailboxes", "their", " If new mail has arrived there since, start a new migration for it first."))).toBe(true);
    expect(screen.queryByRole("button", { name: "Run again" })).not.toBeInTheDocument();
    cleanup();
    // New mail is not older than the limit, so no run copies it.
    await openResults({ job: { before: "2026-07-01T00:00:00Z" } });
    expect(says(text("old mailbox", "its", ""))).toBe(true);
    const all = box().textContent;
    expect(all.indexOf("This page says nothing about the rest.")).toBeLessThan(all.indexOf("Before you delete"));
    cleanup();
    for (const matched of [false, null]) {
      await openResults({ results: { matched } });
      expect(page()).not.toContain("Before you delete");
      cleanup();
    }
  });

  it("tells when the only open points are messages that are too large", async () => {
    const UNTIL = "Keep the old mailbox until you have saved the messages that you need from it. See what to do next";
    const NO_HELP = "Run again does not help here, unless the limit was raised.";
    const failed = (n: number, change: Partial<Results> = {}): Partial<Results> => ({ matched: false, counts: { total: 10, migrated: 10 - n, skipped: 0, failed: n }, ...change });
    const large = [tooLarge(1), tooLarge(1, "IMAP_MESSAGE_TOO_LARGE"), tooLarge(1, "GRAPH_SIGNED_MESSAGE_TOO_LARGE")];
    const filled = () => screen.queryAllByRole("button").filter(isFilled).map(({ textContent }) => textContent);
    await openResults({ job: { status: "Partial" }, results: failed(3, { failures: large }) });
    expect(says(UNTIL)).toBe(true);
    expect(page()).not.toContain("Keep the old mailbox for now.");
    expect(page()).not.toContain("Recommended now.");
    expect(filled()).toEqual([]);
    expect(page().split(NO_HELP)).toHaveLength(4);
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Why messages failed" })).toHaveFocus();
    cleanup();
    // Something else is open too, or the reasons do not cover every failure.
    const more: [Partial<Results>, MailboxProgress][] = [
      [failed(4, { failures: large }), done],
      [failed(4, { failures: [...large, { error: refused, count: 1 }] }), done],
      [failed(3, { failures: large, folders: [aFolder({ destMissing: 1 })] }), done],
      [failed(3, { failures: large, matched: null }), done],
      [failed(3, { failures: large }), { ...done, error: changed }],
    ];
    for (const [results, box] of more) {
      await openResults({ job: { status: "Partial" }, boxes: [box], results });
      expect(says(KEEP), JSON.stringify(results)).toBe(true);
      expect(filled()).toHaveLength(1);
      expect(page()).toContain(NO_HELP);
      cleanup();
    }
    await openResults({ job: { ...batch, status: "Partial", connections: noSecret }, boxes: [done, other], results: failed(1, { failures: [tooLarge(1)] }) });
    expect(says("Keep the old mailboxes until you have saved the messages that you need from them. See what to do next")).toBe(true);
    expect(page()).not.toContain(NO_HELP); // there is no such button
    expect(isFilled(newJob(section("Start a new migration")))).toBe(false);
  });

  it("says how to change what a refused sign-in needs, when the page asks for the password", async () => {
    const WAY = "You can enter a new password with Run again. To change the username or the region, start a new migration.";
    const failed = { status: "Failed" as const, connections: noSecret };
    const boxes = [{ ...done, status: "Failed" as const, error: denied }];
    const results = { matched: null, folders: [] };
    await openResults({ job: failed, boxes, results });
    expect(says(WAY)).toBe(true);
    expect(within(section("What went wrong")).getByRole("link", { name: "start a new migration" })).toHaveAttribute("href", "/migrations/new");
    expect(points()).toEqual(["The mail server refused the sign-in."]);
    cleanup();
    const ways: [Partial<Migration>, MailboxProgress[]][] = [
      [{ ...failed, connections: ready.connections }, boxes], // it has the password
      [failed, [{ ...boxes[0], error: refused }]],
      [{ ...failed, connections: { ...noSecret, from: { ...noSecret.from, auth: "WorkMailImpersonation" } } }, boxes], // it has none
      [{ ...failed, dataDeletedAt: "2027-03-27T12:00:00Z" }, boxes],
    ];
    for (const [job, all] of ways) {
      await openResults({ job, boxes: all, results });
      expect(page(), JSON.stringify(job)).not.toContain("You can enter a new password");
      cleanup();
    }
  });

  it("leads to a new migration when each mailbox needs its password again", async () => {
    const boxes = [{ ...done, status: "Failed" as const, error: denied }, other];
    await openResults({ job: { ...batch, status: "Partial", connections: noSecret }, boxes, results: { matched: null } });
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Start a new migration" })).toHaveFocus();
    const next = section("Start a new migration");
    expect(next).toHaveTextContent("Start a new migration for the same mailboxes. This one needs a password for each mailbox, and they were deleted when the run ended.Mail that is already there is found and not copied twice. Mail that you deleted for good in the new mailbox is copied again.");
    expect(newJob(next)).toHaveAttribute("href", "/migrations/new");
    expect(isFilled(newJob(next))).toBe(true);
    expect(section("What went wrong")).toHaveTextContent("Check the username and the password of this mailbox when you set up the new migration.");
    expect(page()).not.toContain("You can enter a new password");
    cleanup();
    await openResults({ job: { ...batch, status: "Failed", connections: noSecret }, boxes: [boxes[0], { ...boxes[0], id: "b2" }], results: { matched: null, folders: [] } });
    expect(section("What went wrong")).toHaveTextContent("Check the usernames and the passwords of these mailboxes when you set up the new migration.");
    cleanup();
    await openResults({ job: { ...batch, connections: noSecret }, boxes: [done, other] });
    expect(section("Start a new migration")).toHaveTextContent("To copy new mail, start a new migration for the same mailboxes.");
    expect(isFilled(newJob(section("Start a new migration")))).toBe(false); // nothing is open
  });

  it("names the first reasons in the box, and says that there are more", async () => {
    const reason = (nr: number) => anExplained({ code: `R${nr}`, detail: `r${nr}`, diagnosis: `Reason ${nr}.` });
    const boxes = (n: number) => Array.from({ length: n }, (_, i) => ({ ...done, id: `m${i}`, source: `m${i}@old.com`, status: "Failed" as const, error: reason(i) }));
    const open = (n: number) => openResults({ job: { ...batch, status: "Failed", mailboxCount: n }, boxes: boxes(n), results: { matched: null, folders: [] } });
    const three = ["m0@old.com: Reason 0.", "m1@old.com: Reason 1.", "m2@old.com: Reason 2."];
    await open(3);
    expect(points()).toEqual(three);
    cleanup();
    await open(4);
    expect(points()).toEqual([...three, "and 1 more reason below"]);
    cleanup();
    await open(5);
    expect(points()).toEqual([...three, "and 2 more reasons below"]);
    expect(within(section("What went wrong")).getAllByRole("listitem")).toHaveLength(5);
  });

  it("goes to the mailboxes first when messages failed too", async () => {
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [{ ...done, status: "Failed", error: denied }, other], results: { matched: null, failures: [{ error: refused, count: 1 }] } });
    expect(screen.getByRole("heading", { name: "Why messages failed" })).toBeInTheDocument();
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "What went wrong" })).toHaveFocus();
  });

  it("names the mailbox with new mail, and the button that copies it", async () => {
    const boxes = [{ ...done, error: changed }, other];
    await openResults({ job: { ...batch, status: "Partial" }, boxes, results: { matched: false } });
    expect(points()).toEqual(["a@old.com: New mail arrived. Run it again."]);
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes, results: { matched: false, folders: [aFolder({ destMissing: 1 })] } });
    expect(points()[1]).toBe("a@old.com: New mail arrived. Check and repair copies it too.");
    expect(page()).not.toContain("Run it again."); // two orders
  });

  it("says when the run ended", async () => {
    const finishedAt = new Date(2026, 11, 27, 13, 17).toISOString();
    for (const [change, results, text] of [
      [{}, {}, "Ended on 27 December 2026 at 13:17, took 12 min 34 s"],
      [{}, { durationSeconds: null }, "Ended on 27 December 2026 at 13:17"],
      [{ status: "Partial", dataDeletedAt: "2027-03-27T12:00:00Z" }, { matched: null, folders: [] }, "Ended on 27 December 2026 at 13:17, took 12 min 34 s"],
    ] as [Partial<Migration>, Partial<Results>, string][]) {
      await openResults({ job: { finishedAt, ...change }, results });
      expect(says(text), text).toBe(true);
      cleanup();
    }
  });

  it("shows the failed messages in the log with one press", async () => {
    const counts = { total: 20, migrated: 5, skipped: 0, failed: 15 };
    await openResults({ job: { status: "Partial" }, results: { matched: false, counts, failures: [{ error: refused, count: 15 }] } });
    await userEvent.type(screen.getByRole("searchbox"), "abc");
    await userEvent.click(screen.getByRole("button", { name: "Show the 15 failed messages" }));
    expect(screen.getByRole("heading", { name: "Message log" })).toHaveFocus();
    expect(screen.getByRole("checkbox", { name: "Only failed messages" })).toBeChecked();
    expect(screen.getByRole("searchbox")).toHaveValue("");
    // It can be taken back, and pressed again.
    await userEvent.click(screen.getByRole("checkbox"));
    expect(screen.getByRole("checkbox")).not.toBeChecked();
    await userEvent.click(screen.getByRole("button", { name: "Show the 15 failed messages" }));
    expect(screen.getByRole("checkbox")).toBeChecked();
    cleanup();
    // The log can hold failures of an earlier run then.
    await openResults({ job: { status: "Cancelled" }, boxes: [{ ...done, status: "Cancelled" }], results: { matched: null, counts, failures: [{ error: refused, count: 15 }] } });
    expect(screen.getByRole("button", { name: "Show the failed messages" })).toBeInTheDocument();
  });

  it("keeps what helps only after another tool behind a button", async () => {
    await openResults();
    expect(page()).not.toContain("another tool copied");
    const detail = screen.getByRole("button", { name: "If you used another tool before" });
    expect(detail).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(detail);
    expect(detail).toHaveAttribute("aria-expanded", "true");
    expect(says("Mail that another tool copied also gets its missing attachments. If that tool put mail into a different folder, the mail is copied again.")).toBe(true);
  });

  it("leaves on paper what a person can only press", async () => {
    await openResults({ results: { folders: Array.from({ length: 11 }, (_, i) => aFolder({ source: [`F${i}`], dest: [`F${i}`] })) } });
    for (const element of [section("Run it again"), section("Download the report"), screen.getByRole("searchbox"), screen.getByRole("checkbox"), screen.getByRole("button", { name: "Show more folders" })]) {
      expect(element.closest(".print\\:hidden"), element.outerHTML.slice(0, 80)).not.toBeNull();
    }
    for (const element of [box(), section("Messages"), section("Folders"), screen.getByRole("heading", { name: "Message log" })]) expect(element.closest(".print\\:hidden")).toBeNull();
  });
});
