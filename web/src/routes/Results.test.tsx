import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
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

/** Still to come, whenever the tests run. */
const LAST = "2099-03-27T12:00:00Z";

type Answers = Parameters<typeof openStep>[2];

async function openResults(
  { job = {}, results = {}, boxes = [done] }: { job?: Partial<Migration>; results?: Partial<Results>; boxes?: MailboxProgress[] } = {},
  answers: Answers = {},
  step = "results",
) {
  const streams = fakeEventSource();
  const page = await openStep(step, { ...ended, ...job }, {
    "GET /mailboxes": () => json(200, boxes),
    "GET /results": () => json(200, someResults({ logDeletesAt: LAST, ...results })),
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
const tick = () => document.querySelector("svg[data-verdict]:not([inert] *)")?.parentElement?.querySelector("svg.lucide-check") ?? null;
/** The state of the job, which stands beside the heading. */
const chip = (text: string) => within(screen.getByRole("heading", { level: 2 }).parentElement!).queryByText(text);
const numbers = () => Object.fromEntries(screen.getAllByRole("term").map((term) => [term.textContent, term.nextElementSibling!.textContent]));
const row = (folder: string) => within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader").find((cell) => cell.firstElementChild!.textContent === folder)!.closest("tr")!;
/** What stands below the name of a folder on a phone. */
const phone = (folder: string) => row(folder).querySelector("th > div")!.textContent;
const cells = (folder: string) => within(row(folder)).getAllByRole("cell").map((cell) => cell.textContent);
/** The text of a list or a paragraph in the box with the verdict. */
const box = () => document.querySelector("svg[data-verdict]")!.parentElement!;
const points = () => [...box().querySelectorAll("ul li")].map((item) => item.textContent);
/** What to do before the old mailbox goes. `null` when it has to stay. */
const steps = () => {
  const list = box().querySelector("ol");
  return list && [...list.querySelectorAll("li")].map((item) => item.textContent);
};
const ONLY_DOMAIN = "If new mail for your domain still goes to the old mailbox, switch the domain first. Keep the old mailbox for at least 72 hours after the switch.";
/** With the card with the steps, which stands only after a copy that has ended. */
const DOMAIN = `${ONLY_DOMAIN} The steps are under How to switch to the new mailbox.`;
/** After the advice to use Check and repair. */
const ON_PURPOSE = " If somebody deleted them for good in the new mailbox on purpose, do not use it: it brings them back. Then this point is done. The page cannot see this, so its warning stays.";
const DOMAINS = DOMAIN.replaceAll("mailbox", "mailboxes");
const AGAIN = "If new mail has arrived in the old mailbox since this run, choose Run a second pass.";
const ANEW = "If new mail has arrived in the old mailbox since the last run, start a new migration for it.";
const REST = "Look at the rest of its mail in your mail program, and save what you need. This page says nothing about that mail.";
const SAVE = "Save the contacts, calendars and mail rules of the old mailbox. Only mail was copied.";
const PROOF = "Download the report as your proof, before 27 March 2099.";
const STAYS = "The page cannot see this, so its warning stays.";
/** In the list: when a message that no other run can copy is done with. The advice stands before it. */
const HANDLED = `When you have followed this advice, this point is done. ${STAYS}`;
/** In the box, for 1 or more of them. */
const FOLLOWED = (messages: number) => `When you have followed that advice${messages === 1 ? "" : " for each of them"}, this point is done. ${STAYS}`;
const ONE_LARGE = `Save the message that was too large to copy. See which one. When you have saved it or left it out, this point is done. ${STAYS}`;
const LARGE = `Save the messages that were too large to copy. See which ones. When you have saved them or left them out, this point is done. ${STAYS}`;
const section = (heading: string) => screen.getByRole("heading", { name: heading }).closest("section")!;
const isFilled = (element: HTMLElement) => element.classList.contains("bg-primary");
const newJob = (within_: HTMLElement) => within(within_).getByRole("link", { name: "Start a new migration" });
const KEEP = "Keep the old mailbox for now. See what to do next";
const TRUE = "Every message that this migration covers is at the destination.";
/** The server always has a reason. This is what the page would say without one. */
const FALSE = "Not complete.";
const NULL = "Not checked: not every folder was compared.";
const STOPPED = "Not complete: the run stopped before its end.";
const UNREAD = "A folder of the new mailbox could not be read, so nobody knows whether every copy is there.";
const CHANGED = "The old mailbox changed after this run had read its list of messages, for example by new mail.";
const MOVED = "Choose Run a second pass to copy what is new there.";
const SHORT = "Copy ended: some mail may be missing";
const changed = anExplained({ code: "SOURCE_CHANGED", detail: "engine:source-changed", diagnosis: "New mail arrived.", suggestion: "Run it again." });
const lost = anExplained({ code: "MISSING_AT_DESTINATION", detail: "engine:missing-at-destination", diagnosis: "Not found.", suggestion: "Use Check and repair." });
const denied = anExplained({ code: "IMAP_AUTH_FAILED", detail: "imap:auth-failed", diagnosis: "The mail server refused the sign-in.", suggestion: "Check the username and the password." });
const tooLarge = (count: number, code = "GRAPH_MESSAGE_TOO_LARGE") => ({ error: anExplained({ code, detail: code }), count });
const noSecret = { ...ready.connections!, from: { ...ready.connections!.from!, hasSecret: false } };

const helpUrl = "https://emaigrator.com/docs/errors/";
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
    expect(says("Not complete: the old mailbox changed during the run.")).toBe(true);
    expect(points()).toEqual([`${CHANGED} ${MOVED}`]);
    expect(page()).not.toMatch(/New mail arrived|Run it again\./);
  });

  it("says what is missing and what failed, and how to get it", async () => {
    const folders = [aFolder({ destFound: 7, destMissing: 2, failed: 1 }), aFolder({ source: ["Sent"], dest: ["Sent"], destMissing: 1 })];
    await openResults({
      job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: lost }],
      results: { matched: false, folders, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 } },
    });
    expect(says("Not complete: 1 message could not be copied and 3 are missing at the destination.")).toBe(true);
    expect(points()).toEqual([`Check and repair copies the missing messages again.${ON_PURPOSE}`]); // no reason of a failure is known
    expect(page()).not.toContain("Not found.");
    expect(says("Copied and Already there also count the 3 messages that are missing at the destination now.")).toBe(true);
    expect(says("Every message and what became of it. This migration does not store subjects, so the log shows the Message-ID of each message. 3 of the copied messages are not at the destination any more. The log cannot tell which. The table Folders shows in which folders they are missing.")).toBe(true);
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "What to do next" })).toHaveFocus();
    // Only this one brings them back.
    const [first, second] = within(section("What to do next")).getAllByRole("button").filter(({ textContent }) => /^(Run a second pass|Check and repair)$/.test(textContent));
    expect([first.textContent, isFilled(first), second.textContent, isFilled(second)]).toEqual(["Check and repair", true, "Run a second pass", false]);
    expect(first).toHaveAccessibleDescription("Recommended, unless somebody deleted this mail on purpose. Use Check and repair when copied mail is not in the new mailbox any more. It compares both mailboxes and copies what is missing.");
    expect(second).toHaveAccessibleDescription(/^A second pass copies new mail/);
  });

  it("a_refused_folder_is_named_with_its_reason", async () => {
    await openResults({
      job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: refused }],
      results: { matched: null, folders: [aFolder(), closed(["Shared", "Team"])] },
    });
    expect(says("Not complete: 1 folder could not be read at the source.")).toBe(true);
    expect(points()).toEqual(["Folder that could not be read: Shared › Team. The table Folders says what to do."]);
    expect(tick()).toBeNull();
    // First, with the reason in the place of the three numbers. The mailbox does not say it once more.
    expect(within(screen.getByRole("region", { name: "Folders" })).getAllByRole("row")[1]).toBe(row("Shared › Team"));
    expect(cells("Shared › Team")).toEqual(["The server refused the folder.Ask for access.Technical details", "0"]);
    expect(phone("Shared › Team")).toBe("The server refused the folder.Ask for access.Technical details");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(cells("INBOX")).toEqual(["10", "10", "0", "0"]);
    expect(screen.queryByRole("heading", { name: "What went wrong" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Folders" })).toHaveFocus();
  });

  it("gives the reasons in the order of the headline, each with the place that says what to do", async () => {
    const failed = (n: number): Partial<Results> => ({ counts: { total: 10, migrated: 10 - n, skipped: 0, failed: n }, failures: [{ error: refused, count: n }] });
    const boxes = [{ ...done, status: "Partial" as const, error: denied }];
    const folders = [aFolder({ destMissing: 2 }), closed(["Shared", "Team"])];
    await openResults({ job: { status: "Partial" }, boxes, results: { matched: null, folders, ...failed(3) } });
    expect(points()).toEqual([
      "Folder that could not be read: Shared › Team. The table Folders says what to do.",
      "The section Why messages failed says what to do about the 3 messages that could not be copied.",
      `Check and repair copies the missing messages again.${ON_PURPOSE}`,
      denied.diagnosis,
    ]);
    cleanup();
    await openResults({ job: { status: "Partial" }, results: { matched: false, ...failed(1) } });
    expect(points()).toEqual(["The section Why messages failed says what to do about the message that could not be copied."]);
    cleanup();
    // In a batch with their mailbox. The same when the passwords are gone: Run again asks for them.
    const five = Array.from({ length: 5 }, (_, i) => ({ ...done, id: `m${i}`, source: `m${i}@old.com`, dest: `m${i}@new.com`, failed: 1 }));
    const WHAT = "The section Why messages failed says what to do about";
    const ways: [MailboxProgress[], number, string][] = [
      [[{ ...done, failed: 3 }, other], 3, `The messages that could not be copied are from a@old.com. ${WHAT} them.`],
      [[{ ...done, failed: 1 }, other], 1, `The message that could not be copied is from a@old.com. ${WHAT} it.`],
      [five, 5, `The messages that could not be copied are from m0@old.com, m1@old.com, m2@old.com and 2 more. ${WHAT} them.`],
    ];
    for (const [all, n, text] of ways) {
      await openResults({ job: { ...batch, status: "Partial" }, boxes: all, results: { matched: false, ...failed(n) } });
      expect(points()).toEqual([text]);
      cleanup();
    }
    for (const n of [3, 1]) {
      await openResults({ job: { ...batch, status: "Partial", connections: noSecret }, boxes: [{ ...done, failed: n }, other], results: { matched: null, folders: [aFolder(), closed(["Team"])], ...failed(n) } });
      expect(points()).toEqual([
        "Folder that could not be read: Team (a@old.com). The table Folders says what to do.",
        n === 3 ? "The messages that could not be copied are from a@old.com. The section Why messages failed says what to do about them."
          : "The message that could not be copied is from a@old.com. The section Why messages failed says what to do about it.",
      ]);
      cleanup();
    }
  });

  it("says directly below the headline, in bold, that the old mailbox has to stay", async () => {
    const isBold = (text: string) => screen.getByText(text).tagName === "STRONG";
    for (const results of [{ matched: false }, { matched: null, folders: [closed(["Team"])] }, { matched: null, folders: [] }]) {
      await openResults({ results });
      expect(isBold("Keep the old mailbox for now.")).toBe(true);
      expect(box().querySelectorAll("p")[1]).toHaveTextContent(/^Keep the old mailbox for now\./);
      cleanup();
    }
    await openResults({ job: { status: "Partial", dataDeletedAt: "2027-03-27T12:00:00Z" }, results: { matched: null, folders: [] } });
    expect(box().querySelectorAll("p")[1]).toHaveTextContent(KEEP);
    cleanup();
    await openResults({ job: { since: "2024-01-01T00:00:00Z" } });
    expect(isBold("Only a part of the mail is covered:")).toBe(true);
  });

  it("a_refused_folder_is_named_with_its_reason: many, and in a batch with their mailbox", async () => {
    const first = await openResults({ job: { status: "Partial" }, results: { matched: null, folders: ["A", "B", "C", "D", "E"].map((name) => closed([name])) } });
    expect(says("Not complete: 5 folders could not be read at the source.")).toBe(true);
    expect(points()).toEqual(["Folders that could not be read: A, B, C and 2 more. The table Folders says what to do."]);
    first.unmount();
    await openResults({
      job: { ...batch, status: "Partial" }, boxes: [done, other],
      results: { matched: null, folders: [closed(["INBOX"]), { ...closed(["INBOX"]), mailboxId: "b2" }] },
    });
    expect(points()).toEqual(["Folders that could not be read: INBOX (a@old.com), INBOX (b@old.com). The table Folders says what to do."]);
  });

  it("the_answer_has_every_fact_that_holds", async () => {
    const PART = "not every folder was compared";
    const counts = (failed: number) => ({ total: 9, migrated: 9 - failed, skipped: 0, failed });
    const lossy = (n: number) => aFolder({ destMissing: n });
    const ways: [Partial<Results>, string][] = [
      [{ matched: null, folders: [closed(["Team"]), lossy(1)], counts: counts(3) }, "1 folder could not be read at the source, 3 messages could not be copied and 1 is missing at the destination"],
      [{ matched: null, folders: [lossy(2)], counts: counts(3) }, `3 messages could not be copied, 2 are missing at the destination and ${PART}`],
      [{ matched: null, counts: counts(1) }, `1 message could not be copied and ${PART}`],
      [{ matched: false, counts: counts(1200) }, "1,200 messages could not be copied"],
      [{ matched: false, folders: [lossy(1)] }, "1 message is missing at the destination"],
      [{ matched: false, folders: [lossy(2)] }, "2 messages are missing at the destination"],
      [{ matched: false, counts: counts(1), failures: [tooLarge(1)] }, "1 message was too large to copy"],
      [{ matched: false, counts: counts(3), failures: [tooLarge(3)] }, "3 messages were too large to copy"],
      [{ matched: false, folders: [lossy(1)], counts: counts(3), failures: [tooLarge(3)] }, "3 messages could not be copied and 1 is missing at the destination"],
    ];
    for (const [results, text] of ways) {
      await openResults({ job: { status: "Partial" }, results });
      expect(says(`Not complete: ${text}.`), text).toBe(true);
      expect(screen.getAllByRole("status")[0]).toHaveTextContent(text);
      cleanup();
    }
  });

  it("says that a folder of the new mailbox could not be read, also when another error comes first", async () => {
    const without = { sourceCount: null, destFound: null, destMissing: null };
    const unread = anExplained({ code: "NOT_CHECKED", detail: "engine:not-checked", diagnosis: UNREAD });
    for (const error of [unread, lost, null]) {
      await openResults({ job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error }], results: { matched: null, folders: [aFolder(without), aFolder({ source: ["Sent"], destMissing: 1 })] } });
      expect(points(), error?.code).toEqual([`Check and repair copies the missing message again.${ON_PURPOSE.replace("deleted them", "deleted it").replace("brings them", "brings it")}`, UNREAD]);
      cleanup();
    }
    // A mailbox that did not end says it by its status, and a refused folder has its own reason.
    for (const [box, folder] of [[{ ...done, status: "Cancelled" as const }, aFolder(without)], [done, closed(["Team"])]] as const) {
      await openResults({ job: { status: "Partial" }, boxes: [box], results: { matched: null, folders: [folder] } });
      expect(page()).not.toContain(UNREAD);
      cleanup();
    }
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [{ ...done, error: unread }, { ...other, error: lost }], results: { matched: null, folders: [aFolder(without), aFolder({ ...without, mailboxId: "b2" })] } });
    expect(points().filter((text) => text.includes(UNREAD))).toEqual([`a@old.com, b@old.com: ${UNREAD}`]);
  });

  it("the_answer_says_when_it_was_checked", async () => {
    const at = new Date(2026, 11, 27, 10, 5).toISOString(); // the time of the browser
    const text = "Checked on 27 December 2026 at 10:05. Mail that reached the old mailbox later is not in this result.";
    const later = () => screen.getByText(/Mail that reached the old mailbox later/);
    for (const [matched, checkedAt, isThere] of [[true, at, true], [false, at, true], [null, at, false], [true, null, false]] as const) {
      const { unmount } = await openResults({ results: { matched, checkedAt } });
      expect(says(text), `${matched} ${checkedAt}`).toBe(isThere);
      if (!isThere) expect(page()).not.toContain("Checked on");
      // The list says it already, but not on paper.
      else expect(later().matches(".hidden.print\\:inline")).toBe(matched);
      unmount();
    }
    await openResults({ job: { before: "2026-07-01T00:00:00Z" }, results: { checkedAt: at } });
    expect(steps()).not.toContain(AGAIN);
    expect(later()).not.toHaveClass("hidden");
  });

  it("says when the folders with numbers were compared, although others were not", async () => {
    const checkedAt = new Date(2026, 11, 27, 10, 5).toISOString();
    const compared = 'The folders that show a number "in source" were compared on 27 December 2026 at 10:05 or later.';
    const without = { sourceCount: null, destFound: null, destMissing: null };
    const folders = [aFolder(), aFolder({ source: ["Sent"], dest: ["Sent"], ...without })];
    const some = await openResults({ job: { status: "Failed" }, results: { matched: null, checkedAt, folders } });
    expect(says(STOPPED)).toBe(true);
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

  it("names the folder that the new mailbox refused", async () => {
    const taken = anExplained({ code: "GRAPH_FOLDER_NAME_TAKEN", detail: "graph:409:ErrorFolderExists", diagnosis: "The name is taken.", suggestion: "Look for this folder." });
    const stopped = { ...done, status: "Failed" as const, error: taken, currentFolder: ["Projects", "2024"] };
    await openResults({ job: { status: "Failed" }, boxes: [stopped], results: { matched: null, folders: [] } });
    expect(points()).toEqual(["The name is taken. Folder in the new mailbox: Projects › 2024."]);
    expect(section("What went wrong")).toHaveTextContent("The name is taken. Folder in the new mailbox: Projects › 2024.Look for this folder.");
    cleanup();
    await openResults({ job: { ...batch, status: "Failed" }, boxes: [stopped, { ...stopped, id: "b2", source: "b@old.com", dest: "b@new.com", currentFolder: ["Projects", "2024"] }], results: { matched: null, folders: [] } });
    expect(points()).toEqual(["a@old.com, b@old.com: The name is taken. Folders in the new mailboxes: Projects › 2024 (a@new.com), Projects › 2024 (b@new.com)."]);
    cleanup();
    // The sentence begins with the only mailbox.
    await openResults({ job: { ...batch, status: "Failed" }, boxes: [stopped, other], results: { matched: null, folders: [] } });
    expect(points()).toEqual(["a@old.com: The name is taken. Folder in the new mailbox: Projects › 2024 (a@new.com)."]);
  });

  it("a_job_without_a_folder_says_so", async () => {
    const empty: Partial<Results> = { matched: null, folders: [], checkedAt: null };
    for (const [job, verdict, way] of [
      [{ includeFolders: [["Work"]] }, "No folder in the old mailbox fits the folders that you chose.", "To copy mail, choose other folders in a new migration."],
      [{ ...batch, excludeFolders: [["INBOX"]] }, "No folder in the old mailboxes fits the folders that you chose.", "To copy mail, choose other folders in a new migration."],
      [{}, "This migration covered no folder.", "To copy mail, start a new migration."],
    ] as [Partial<Migration>, string, string][]) {
      await openResults({ job, results: empty, ...(job.isBatch ? { boxes: [done, other].map((one) => ({ ...one, total: 0, migrated: 0 })) } : {}) });
      expect(box()).toHaveTextContent(verdict);
      expect(says(`Keep the old mailbox${job.isBatch ? "es" : ""} for now. ${way}`)).toBe(true);
      // An empty log and a report of nothing help nobody.
      expect(screen.queryByRole("heading", { name: /Message log|Download/ })).not.toBeInTheDocument();
      expect(isFilled(newJob(box()))).toBe(true);
      // What was chosen explains it, so it stands above the advice and the button.
      expect(page()).not.toMatch(/Only a part of the mail|says nothing about the rest/);
      expect(says("You chose:")).toBe(Boolean(job.includeFolders ?? job.excludeFolders));
      if (says("You chose:")) expect(box().textContent).toMatch(/You chose:(Only|Not) these folders: .*Keep the old mailbox(es)? for now\..*Start a new migration$/);
      cleanup();
    }
    await openResults({ results: empty });
    // Another run would copy nothing either.
    expect(screen.queryByRole("button", { name: /Run again|Run a second pass|Check and repair/ })).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Nothing was copied");
    expect(chip("Finished")).not.toBeInTheDocument();
    expect(document.title).toBe("Nothing was copied: alice@example.com - EMaigrator");
    expect(screen.queryByRole("region", { name: "Folders" })).not.toBeInTheDocument();
  });

  it("offers Run again when the only folder in scope came during the run", async () => {
    await openResults({ job: { includeFolders: [["Work"]] }, boxes: [{ ...done, error: changed }], results: { matched: null, folders: [], checkedAt: null } });
    expect(says("This migration covered no folder.")).toBe(true); // by now there is one that fits
    expect(says(`${CHANGED} Choose Run a second pass to copy what is new there.`)).toBe(true);
    expect(page()).not.toContain("choose other folders");
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "What to do next" })).toHaveFocus();
    expect(isFilled(screen.getByRole("button", { name: "Run a second pass" }))).toBe(true);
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
    const NOTE = "In source can be higher than Found at destination: it also counts mail that arrived or was moved there after this run had read its list of messages. Another run copies mail that you moved to another folder in between to that folder too.";
    for (const [error, folder, isThere] of [[changed, aFolder({ sourceCount: 12 }), true], [lost, aFolder({ destMissing: 1 }), false], [null, aFolder(), false], [changed, closed(["Team"]), false]] as const) {
      await openResults({ results: { matched: false, folders: [folder] }, boxes: [{ ...done, error }] });
      expect(says(NOTE), `${error?.code} ${folder.source[0]}`).toBe(isThere);
      cleanup();
    }
    await openResults({ job: { ...batch, connections: noSecret }, boxes: [{ ...done, error: changed }, other], results: { matched: false } });
    expect(says(NOTE)).toBe(true);
  });

  it("says below the table what else a number means", async () => {
    const DATES = "In source counts only mail inside the dates that this migration covers.";
    const HIGHER = "Found at destination can be higher than In source: mail that is no longer in the source folder, or that the old server has numbered anew, is still counted.";
    const without = aFolder({ sourceCount: null, destFound: null, destMissing: null });
    const ways: [Partial<Migration>, FolderResult, boolean, boolean][] = [
      [{}, aFolder(), false, false],
      [{ since: "2024-01-01T00:00:00Z" }, aFolder(), true, false],
      [{ before: "2026-07-01T00:00:00Z" }, aFolder({ destFound: 11 }), true, true],
      [{ includeFolders: [["INBOX"]] }, aFolder({ sourceCount: 11 }), false, false],
      [{ since: "2024-01-01T00:00:00Z" }, without, false, false], // no number to explain
    ];
    for (const [job, folder, hasDates, isHigher] of ways) {
      await openResults({ job, results: { folders: [folder] } });
      expect([says(DATES), says(HIGHER)], JSON.stringify(job)).toEqual([hasDates, isHigher]);
      cleanup();
    }
  });

  it("shows the numbers of a folder under their names, also on a phone", async () => {
    await openResults({ job: { status: "Partial" }, results: { matched: false, folders: [aFolder({ sourceCount: 9, destFound: 6, destMissing: 2, failed: 1 })] } });
    const table = screen.getByRole("region", { name: "Folders" });
    expect(within(table).getAllByRole("columnheader").map((head) => head.textContent)).toEqual(["Folder", "In source", "Found at destination", "Missing at destination", "Failed"]);
    expect(cells("INBOX")).toEqual(["9", "6", "2", "1"]);
    expect(phone("INBOX")).toBe("9 in source, 6 found at destination2 missing at destination1 failed");
    expect(says("Missing at destination: messages that were copied and are not there any more. Messages that could not be copied are under Failed.")).toBe(true);
  });

  it("shows the four numbers of the run, and how long it took", async () => {
    await openResults({ results: { counts: { total: 3201, migrated: 3180, skipped: 18, failed: 3 } } });
    expect(numbers()).toEqual({ Copied: "3,180", "Already there": "18", Failed: "3", Total: "3,201" });
    expect(page()).toContain(", took 12 min 34 s");
    expect(page()).not.toContain("did not finish");
    expect(page()).not.toContain("earlier run");
    cleanup();
    // It keeps the numbers of the run before.
    await openResults({ job: { status: "Partial" }, results: { matched: null, folders: [aFolder(), closed(["Team"])] } });
    expect(says("These numbers can also include messages of an earlier run that this run did not look at.")).toBe(true);
    expect(page()).not.toContain("did not finish");
  });

  it("leaves the total out when a mailbox did not end, and counts those that never began", async () => {
    const never = (nr: number) => ({ ...other, id: `n${nr}`, source: `n${nr}@old.com`, dest: `n${nr}@new.com`, status: "Cancelled" as const, startedAt: null });
    await openResults({
      job: { ...batch, status: "Cancelled", mailboxCount: 4 }, boxes: [{ ...done, status: "Cancelled" }, never(1), never(2), never(3)],
      results: { matched: null, counts: { total: 9, migrated: 4, skipped: 0, failed: 0 } },
    });
    expect(numbers()).toEqual({ Copied: "4", "Already there": "0", Failed: "0" });
    expect(says("This run did not finish, so these numbers may not include every message. They can also include messages of an earlier run that this run did not look at.")).toBe(true);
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
    const boxes = ["a", "b", "c", "d", "e"].map((name) => ({ ...done, id: name, source: `${name}@old.com`, dest: `${name}@new.com`, status: "Failed" as const, error: denied }));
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
    expect(list).toHaveTextContent("12 messages with this problem: The message is too large.Copy it by hand.");
    expect(list.textContent.split("The message is too large.")).toHaveLength(2);
    expect(list).not.toHaveTextContent("MESSAGE_TOO_LARGE");
    await userEvent.click(within(list).getByRole("button", { name: "Technical details" }));
    expect(list).toHaveTextContent("MESSAGE_TOO_LARGE graph:413");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument(); // it is no news
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Why messages failed" })).toHaveFocus();
  });

  it("mail_new_16_notes_say_what_changed_and_are_no_failures", async () => {
    const redated = anExplained({
      code: "GMAIL_DATE_FROM_HEADER", detail: "gmail:date-from-header", helpUrl,
      diagnosis: "This mail has arrived, but Gmail may show another date for it.", suggestion: "Nothing to do.",
    });
    const notes = [{ error: redated, count: 2 }];
    await openResults({ results: { notes, aiHelp: true } });
    await waitFor(() => expect(tick()).not.toBeNull());
    expect(says(TRUE)).toBe(true);
    const list = section("Copied, with a change");
    expect(within(list).getAllByRole("listitem")).toHaveLength(1);
    expect(list).toHaveTextContent("2 messages: This mail has arrived, but Gmail may show another date for it.Nothing to do.");
    // True also when the check misses one of them.
    expect(list).toHaveTextContent("This mail was copied and does not count as failed. The change itself asks nothing of you.");
    expect(within(list).getByRole("link")).toHaveAttribute("href", helpUrl);
    // Nobody has to do anything about it, and it has the colour of no problem.
    expect(within(list).queryByRole("button")).not.toBeInTheDocument();
    expect(list.querySelector("[class*=throttled], [class*=warning], [class*=error], [class*=destructive]")).toBeNull();
    expect(numbers()).toMatchObject({ Copied: "10", Failed: "0" });
    expect(screen.queryByRole("heading", { name: "Why messages failed" })).not.toBeInTheDocument();
    cleanup();

    await openResults({ job: { status: "Partial" }, results: { matched: false, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 }, failures: [tooLarge(1)], notes } });
    const failed = screen.getByRole("heading", { name: "Why messages failed" });
    expect(failed.compareDocumentPosition(screen.getByRole("heading", { name: "Copied, with a change" }))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(points()).not.toContainEqual(expect.stringContaining("date"));
    cleanup();

    // After "Delete my data" the program has no list of failures either.
    for (const some of [{}, { job: { dataDeletedAt: "2027-03-27T12:00:00Z" }, results: { notes } }]) {
      await openResults(some);
      expect(screen.queryByRole("heading", { name: "Copied, with a change" })).not.toBeInTheDocument();
      cleanup();
    }
  });

  it("f12_failure_links_to_its_help_page", async () => {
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
    expect(says("The first 10 of 115 folders. No folder has a missing or a failed message.")).toBe(true);
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toHaveLength(110);
    expect(row("F10")).toHaveFocus();
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toHaveLength(115);
  });

  it("shows the folders with messages before the empty ones, also after more are shown", async () => {
    const folders = Array.from({ length: 30 }, (_, i) => aFolder({ source: [`F${i}`], dest: [`F${i}`], ...(i % 2 ? {} : { sourceCount: 0, destFound: 0 }) }));
    const odd = Array.from({ length: 15 }, (_, i) => `F${2 * i + 1}`);
    const even = Array.from({ length: 15 }, (_, i) => `F${2 * i}`);
    await openResults({ results: { folders } });
    const names = () => within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader").map((cell) => cell.firstElementChild!.textContent);
    expect(names()).toEqual(odd.slice(0, 10));
    await userEvent.click(screen.getByRole("button", { name: "Show more folders" }));
    expect(names()).toEqual([...odd, ...even]);
    expect(row("F21")).toHaveFocus();
  });

  it("shows 100 folders at first when new mail arrived in one of them", async () => {
    const folders = Array.from({ length: 115 }, (_, i) => aFolder({ source: [`F${i}`], dest: [`F${i}`] }));
    await openResults({ job: { status: "Partial" }, boxes: [{ ...done, status: "Partial", error: changed }], results: { matched: false, folders } });
    expect(within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader")).toHaveLength(100);
    expect(says("The first 100 of 115 folders.")).toBe(true);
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

  it("shows a folder that could not be read before all others, because the box leads to it", async () => {
    const folders = [...Array.from({ length: 101 }, (_, i) => aFolder({ source: [`F${i}`], dest: [`F${i}`], failed: 1 })), closed(["Team"])];
    await openResults({ job: { status: "Partial" }, results: { matched: null, folders } });
    const names = within(screen.getByRole("region", { name: "Folders" })).getAllByRole("rowheader").map((cell) => cell.firstElementChild!.textContent);
    expect(names.slice(0, 3)).toEqual(["Team", "F0", "F1"]);
  });

  it("says so when a folder was not compared", async () => {
    await openResults({ job: { status: "Failed" }, results: { matched: null, folders: [aFolder({ sourceCount: null, destFound: null, destMissing: null })] } });
    expect(cells("INBOX")).toEqual(["Not checked", "0"]);
  });

  it("keeps the numbers after the records were deleted, and promises nothing more", async () => {
    const failed: Partial<Migration> = { status: "Partial", dataDeletedAt: "2027-03-27T12:00:00Z" };
    const first = await openResults({ job: failed, results: { matched: null, folders: [], checkedAt: null, logDeletesAt: null } });
    expect(says("The records of this migration were deleted on 27 March 2027.")).toBe(true);
    expect(says("Deleted: the message log, the folder names and numbers, and any stored passwords and keys. No mail was deleted.")).toBe(true);
    expect(says("The mailbox addresses, the numbers below and the other settings stay. This page can no longer tell whether the mailboxes match, and it can no longer name single messages.")).toBe(true);
    expect(says("Any backups of the database keep the old records until you delete those backups.")).toBe(true);
    expect(box().parentElement!.querySelector("svg.lucide-trash2")).not.toBeNull();
    expect(tick()).toBeNull();
    expect(numbers()).toMatchObject({ Copied: "10" });
    expect(says(KEEP)).toBe(true);
    expect(says("The records of this migration were deleted, so it cannot run again. Start a new migration for the same mailboxes. Mail that is already there is found and not copied twice.")).toBe(true);
    expect(isFilled(newJob(section("Check again")))).toBe(true);
    await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
    expect(screen.getByRole("heading", { name: "Check again" })).toHaveFocus();
    expect(screen.queryByRole("button", { name: /Run again|Run a second pass|Check and repair/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: /Message log|Download/ })).not.toBeInTheDocument();
    expect(first.asked("GET /audit")).toBe(0);
    first.unmount();
    await openResults({ job: { ...failed, status: "Completed" }, results: { matched: null, folders: [] } });
    expect(says(KEEP)).toBe(false);
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy complete");
    expect(isFilled(newJob(section("Copy more mail")))).toBe(false); // nothing is open
    expect(says("The records of this migration were deleted, so it cannot run again. To copy new mail, start a new migration.")).toBe(true);
    // There is no report any more, and the server has forgotten the folder lists.
    const FORGOTTEN = "If this migration was set to copy only some folders, look at the other folders of the old mailbox and save what you need. This page can no longer say which folders were left out.";
    expect(steps()).toEqual([FORGOTTEN, ONLY_DOMAIN, ANEW, SAVE]);
    expect(box().querySelector("ol .print\\:hidden")).toBeNull(); // no grey line says it on paper
    cleanup();
    await openResults({ job: { ...failed, status: "Completed", since: "2024-01-01T00:00:00Z" }, results: { matched: null, folders: [] } });
    expect(steps()).toEqual([REST, FORGOTTEN.replace("was set", "was also set"), ONLY_DOMAIN, ANEW, SAVE]);
    expect(points()).toEqual(["Only mail since 1 January 2024"]);
    expect(page()).not.toContain("No folder was in the scope");
  });

  it("still says what was wrong after the records were deleted, without an advice that is not possible any more", async () => {
    const deleted: Partial<Migration> = { status: "Completed", dataDeletedAt: "2027-03-27T12:00:00Z" };
    for (const error of [changed, lost]) {
      await openResults({ job: deleted, boxes: [{ ...done, error }], results: { matched: null, folders: [], checkedAt: null } });
      expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent(SHORT);
      expect(says(KEEP)).toBe(true);
      expect(screen.getByRole("heading", { name: "What went wrong" }).parentElement).toHaveTextContent(error.diagnosis);
      expect(page()).not.toMatch(/Run it again|Use Check and repair|How to switch/);
      await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
      expect(screen.getByRole("heading", { name: "Check again" })).toHaveFocus();
      cleanup();
    }
  });

  it("gives the advice of a new run also when each mailbox needs its password again", async () => {
    const boxes = [{ ...done, status: "Partial" as const, error: changed }, other];
    const folders = [aFolder({ destMissing: 2 }), aFolder({ mailboxId: "b2" }), closed(["Team"])];
    await openResults({ job: { ...batch, status: "Partial", connections: noSecret }, boxes, results: { matched: false, folders, failures: [{ error: lost, count: 1 }] } });
    expect(says(`a@old.com: ${CHANGED} Check and repair copies what is new there too.`)).toBe(true);
    expect(says(`The missing messages are from a@old.com. Check and repair copies them again.${ON_PURPOSE}`)).toBe(true);
    expect(page()).not.toMatch(/cannot run again|says why/);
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

  it.each(["the first one", "one after the line was cut", "one after 31 seconds in another tab"])("keeps what a person writes over a snapshot: %s", async (way) => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    let answer: (() => void) | null = null;
    let isSlow = false;
    let job: Partial<Migration> = { ...ended, status: "Partial", connections: noSecret };
    const { cut, snapshot, status, save } = await openResults({ job, results: { matched: false } }, {
      "GET ": () => (isSlow ? new Promise((resolve) => { answer = () => resolve(json(200, aMigration(job))); }) : json(200, aMigration(job))),
    });
    if (way !== "the first one") snapshot("Partial");
    await user.click(await screen.findByRole("button", { name: "Run a second pass" }));
    const field = document.querySelector<HTMLInputElement>("main input[type=password]")!;
    await user.type(field, "pw-1");
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    isSlow = true;
    if (way.includes("cut")) cut();
    if (way.includes("tab")) {
      const tab = (isHidden: boolean) => act(() => {
        vi.spyOn(document, "hidden", "get").mockReturnValue(isHidden);
        document.dispatchEvent(new Event("visibilitychange"));
      });
      tab(true);
      await act(() => vi.advanceTimersByTimeAsync(31_000));
      tab(false);
    }
    await act(() => vi.advanceTimersByTimeAsync(5_000));
    snapshot("Partial");
    await waitFor(() => expect(answer).not.toBeNull());
    // The result can be old, so nobody sees it now, and the focus is not on something that is hidden.
    expect(field).not.toBeVisible();
    // It keeps its height, and nothing scrolls, so a reader stays at the same place.
    expect(field.closest("[hidden]")).toBeNull();
    expect(field.closest("[inert]")).not.toBeNull(); // a button with a transition can be reached for a moment without it
    expect(focus.mock.lastCall).toEqual([{ preventScroll: true }]);
    expect(screen.queryByRole("term")).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
    isSlow = false;
    act(() => answer!());
    await waitFor(() => expect(field).toBeVisible());
    expect(field.closest("[inert]")).toBeNull();
    expect(field).toHaveValue("pw-1");
    expect(field).toHaveFocus();
    expect(focus.mock.lastCall).toEqual([{ preventScroll: true }]);
    // A newer run ends it.
    save(job = { ...job, finishedAt: "2026-12-27T12:00:00Z" });
    status("Partial");
    await waitFor(() => expect(field).not.toBeInTheDocument());
  });

  it("moves nothing while the result is in doubt: the box and the reports keep their place, and the reader the focus", async () => {
    let answer: (() => void) | null = null;
    let isSlow = false;
    const { snapshot } = await openResults({}, {
      "GET ": () => (isSlow ? new Promise((resolve) => { answer = () => resolve(json(200, aMigration(ended))); }) : json(200, aMigration(ended))),
    });
    const verdict = await screen.findByText(TRUE);
    const report = screen.getByRole("link", { name: "Report to print (PDF)" });
    const how = screen.getByRole("link", { name: "How to switch to the new mailbox" });
    isSlow = true;
    for (const link of [report, how]) {
      act(() => link.focus());
      answer = null;
      snapshot("Completed");
      await waitFor(() => expect(answer).not.toBeNull());
      for (const part of [verdict, report, screen.getByText(/^Ended on/)]) {
        expect(part).toBeInTheDocument();
        expect(part).not.toBeVisible();
        expect(part.closest("[inert]")).not.toBeNull();
        expect(part.closest("[hidden]")).toBeNull();
      }
      expect(screen.getByRole("status", { name: "Loading the results" })).toBeVisible();
      expect(screen.getByText("Loading the results")).toBeVisible();
      expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
      act(() => answer!());
      await waitFor(() => expect(verdict).toBeVisible());
      expect(screen.queryByRole("status", { name: "Loading the results" })).not.toBeInTheDocument();
      expect(link).toHaveFocus();
    }
  });

  it("shows no message log of a job without a folder, also not in doubt", async () => {
    let answer: (() => void) | null = null;
    let isSlow = false;
    const { snapshot, asked } = await openResults({ results: { matched: null, folders: [], checkedAt: null } }, {
      "GET ": () => (isSlow ? new Promise((resolve) => { answer = () => resolve(json(200, aMigration(ended))); }) : json(200, aMigration(ended))),
    });
    await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Nothing was copied"));
    const before = asked("GET /audit");
    isSlow = true;
    snapshot("Completed");
    await waitFor(() => expect(answer).not.toBeNull());
    expect(screen.queryByRole("heading", { name: "Message log" })).not.toBeInTheDocument();
    act(() => answer!());
    await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Nothing was copied"));
    expect(asked("GET /audit")).toBe(before);
  });

  it("leaves the focus where the person took it while the result was hidden", async () => {
    let answer: (() => void) | null = null;
    let isSlow = false;
    const job: Partial<Migration> = { ...ended, status: "Partial", connections: noSecret };
    const { snapshot } = await openResults({ job, results: { matched: false } }, {
      "GET ": () => (isSlow ? new Promise((resolve) => { answer = () => resolve(json(200, aMigration(job))); }) : json(200, aMigration(job))),
    });
    await userEvent.click(await screen.findByRole("button", { name: "Run a second pass" }));
    const field = document.querySelector<HTMLInputElement>("main input[type=password]")!;
    isSlow = true;
    snapshot("Partial");
    await waitFor(() => expect(answer).not.toBeNull());
    act(() => screen.getByRole("searchbox").focus());
    act(() => answer!());
    await waitFor(() => expect(field).toBeVisible());
    expect(screen.getByRole("searchbox")).toHaveFocus();
    // The field is forgotten, also by the next doubt.
    const title = screen.getByRole("heading", { level: 2 });
    act(() => title.focus());
    answer = null;
    snapshot("Partial");
    await waitFor(() => expect(answer).not.toBeNull());
    act(() => answer!());
    await waitFor(() => expect(field).toBeVisible());
    expect(title).toHaveFocus();
  });

  it.each([true, false])("opens the run also when it begins before the answer, but not for a person who has gone: gone %s", async (isGone) => {
    let answer: () => void = () => {};
    const { status, save, step } = await openResults({ job: { status: "Partial" }, results: { matched: false } }, {
      "POST /rerun": (keep) => new Promise((resolve) => { answer = () => resolve(keep({ status: "Running", finishedAt: null })); }),
    });
    await userEvent.click(screen.getByRole("button", { name: "Run a second pass" }));
    save({ status: "Running", finishedAt: null });
    status("Running");
    await waitFor(() => expect(screen.queryByRole("button", { name: /^(Run a second pass|Starting…)$/ })).not.toBeInTheDocument());
    if (isGone) await act(() => router.navigate("/people"));
    await act(async () => answer());
    if (isGone) expect(router.state.location.pathname).toBe("/people");
    else await waitFor(() => expect(step()).toBe("run"));
  });

  it.each(["a click", "the middle button, which opens a new tab"])("leads to sign-in when the session has ended and the person asks for a report: %s", async (way) => {
    let isOut = false;
    const { asked } = await openResults({}, {
      "GET ": () => (isOut ? refusal(401, "UNAUTHENTICATED", "Sign in first.") : json(200, aMigration(ended))),
    });
    await waitFor(() => expect(tick()).not.toBeNull());
    const before = asked("GET ");
    isOut = true;
    // The browser keeps the refusal of a download to itself.
    const report = screen.getByRole("link", { name: "Report to print (PDF)" });
    fireEvent(report, new MouseEvent("auxclick", { bubbles: true, button: 2 })); // for the menu
    expect(asked("GET ")).toBe(before);
    if (way === "a click") await userEvent.click(report);
    else fireEvent(report, new MouseEvent("auxclick", { bubbles: true, button: 1 }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(router.state.location.state).toEqual({ from: `/migrations/${id}/results` }); // and back to this page
    expect(asked("GET ")).toBe(before + 1);
  });

  it("brings a reader who is far down to the reason why the job could not be read", async () => {
    let isBroken = false;
    const { snapshot } = await openResults({}, {
      "GET ": () => (isBroken ? refusal(500, "INTERNAL", "Something went wrong on the server.") : json(200, aMigration(ended))),
    });
    await waitFor(() => expect(tick()).not.toBeNull());
    const log = screen.getByRole("heading", { name: "Message log" });
    act(() => log.focus());
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    isBroken = true;
    snapshot("Completed");
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveFocus()); // the effect runs after the alert is there
    expect(focus.mock.lastCall).toEqual([]); // so that the browser scrolls to it
    isBroken = false;
    snapshot("Completed");
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(log).toHaveFocus();
    // Also to a place that is hidden in the meantime.
    const report = screen.getByRole("link", { name: "Report to print (PDF)" });
    act(() => report.focus());
    isBroken = true;
    snapshot("Completed");
    await screen.findByRole("alert");
    await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveFocus());
    isBroken = false;
    snapshot("Completed");
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(report).toHaveFocus();
    // Nobody takes a field away from a person who writes.
    act(() => screen.getByRole("searchbox").focus());
    isBroken = true;
    snapshot("Completed");
    await screen.findByRole("alert");
    expect(screen.getByRole("searchbox")).toHaveFocus();
  });

  it("brings a reader who only scrolls to the reason too: the title has the focus already", async () => {
    let isBroken = false;
    const { snapshot } = await openResults({}, {
      "GET ": () => (isBroken ? refusal(500, "INTERNAL", "Something went wrong on the server.") : json(200, aMigration(ended))),
    });
    await waitFor(() => expect(tick()).not.toBeNull());
    const title = screen.getByRole("heading", { level: 2 });
    expect(title).toHaveFocus();
    const scroll = vi.spyOn(HTMLElement.prototype, "scrollIntoView");
    isBroken = true;
    snapshot("Completed");
    await screen.findByRole("alert");
    await waitFor(() => expect(scroll.mock.contexts).toEqual([title]));
  });

  describe("two old mailboxes in one new one", () => {
    const OPEN = "More than one old mailbox went into c@new.com (from a@old.com, b@old.com). A message that was in more than one of them can be missing there, or be without its attachments, and this page cannot always see it.";
    const HOW = "In the old mailboxes, look for mail that was sent to more than one of these addresses, or from one of them to another. Find each message in the new mailbox and compare the attachments. Copy by hand what is missing.";
    const KEEP_ALL = "Keep the old mailboxes until you have done these steps:";
    const FOUND = "The check found a copy of every message, but it cannot always tell apart mail that more than one of the old mailboxes had.";
    const into = [{ ...done, dest: "c@new.com" }, { ...other, dest: "C@new.com" }];

    it("have no tick, also when the check found every copy", async () => {
      const copied: AuditEntry = { id: "1", mailboxId: "b2", subject: null, messageId: "<1@x>", date: null, sourceFolder: ["Inbox"], destFolder: ["Inbox"], sizeBytes: 1, status: "Migrated", error: null };
      await openResults(
        { job: batch, boxes: [...into, { ...done, id: "b3", source: "d@old.com", dest: "d@new.com" }], results: { counts: { total: 1, migrated: 1, skipped: 0, failed: 0 }, folders: [aFolder({ destFound: 1 })] } },
        { "GET /audit": () => json(200, { items: [copied], nextAfter: null }) },
      );
      expect(tick()).toBeNull();
      expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent(SHORT);
      expect(chip("Needs your attention")).toBeInTheDocument();
      expect(says(FOUND)).toBe(true);
      expect(says(KEEP_ALL)).toBe(true);
      expect(steps()![0]).toBe(`${OPEN} ${HOW} Then this point is done. The page cannot see this, so its warning stays.`);
      expect(steps()!.at(-1)).toBe("Download the report, before 27 March 2099.");
      expect(section("Download the report")).not.toHaveTextContent("proof");
      expect(section("Download the report")).toHaveTextContent("The report has the numbers of each folder on both sides. It does not list single messages.");
      const log = await screen.findByRole("region", { name: "Message log" });
      expect(log).toHaveTextContent("Copied");
      expect(log).not.toHaveTextContent("At the destination");
      expect(isFilled(screen.getByRole("button", { name: "Run a second pass" }))).toBe(false); // a new run does not help
    });

    it("say so beside what else a person has to do", async () => {
      await openResults({ job: { ...batch, status: "Partial" }, boxes: into, results: { matched: false, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 }, failures: [tooLarge(1)] } });
      expect(says("Not complete: 1 message was too large to copy.")).toBe(true);
      expect(steps()!.join()).toContain(`${OPEN} ${HOW}`);
    });

    it("are a reason while another run is needed", async () => {
      await openResults({ job: { ...batch, status: "Partial" }, boxes: into, results: { matched: false, folders: [aFolder({ destMissing: 2 })] } });
      expect(says("Not complete: 2 messages are missing at the destination.")).toBe(true);
      expect(steps()).toBeNull();
      expect(points()).toContain(`${OPEN} ${HOW}`);
    });

    it("keep their step after the deletion", async () => {
      await openResults({ job: { ...batch, dataDeletedAt: "2027-03-27T12:00:00Z" }, boxes: into, results: { matched: null, folders: [], checkedAt: null } });
      expect(says(KEEP_ALL)).toBe(true);
      expect(steps()![0]).toContain(HOW);
    });

    it("are no pair while one of them had no mail to copy", async () => {
      await openResults({ job: batch, boxes: [into[0]!, { ...into[1]!, total: 0, migrated: 0 }] });
      expect(tick()).not.toBeNull();
      expect(page()).not.toContain("More than one old mailbox");
    });

    it("are told apart as the server does it, by A to Z only", async () => {
      await openResults({ job: batch, boxes: [{ ...done, dest: "\u00c4@new.com" }, { ...other, dest: "\u00e4@new.com" }] });
      expect(tick()).not.toBeNull();
      expect(page()).not.toContain("More than one old mailbox");
    });
  });

  it("doubts the result also after the first snapshot, and says why the job could not be read", async () => {
    let isBroken = false;
    const { snapshot } = await openResults({}, {
      "GET ": () => (isBroken ? refusal(500, "INTERNAL", "Something went wrong on the server.") : json(200, aMigration(ended))),
    });
    await waitFor(() => expect(tick()).not.toBeNull());
    isBroken = true;
    snapshot("Completed");
    expect(tick()).toBeNull(); // a whole run could have ended between the reading and the stream
    const details = document.querySelector("#folders")!;
    expect(details.closest("[hidden]")).toBeNull();
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(details.closest("[hidden]")).not.toBeNull(); // else a reader far down sees an empty screen, and not the reason
    expect(screen.queryByText("Loading the results")).not.toBeInTheDocument();
    isBroken = false;
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(tick()).not.toBeNull());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(details).toBeVisible();
  });

  it("still says that nothing was copied after the records were deleted", async () => {
    await openResults({ job: { dataDeletedAt: "2027-03-27T12:00:00Z" }, results: { matched: null, folders: [], checkedAt: null, counts: { total: 0, migrated: 0, skipped: 0, failed: 0 } } });
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Nothing was copied");
    expect(chip("Finished")).not.toBeInTheDocument();
    expect(page()).toContain("Keep the old mailbox for now.");
  });

  it("does not call a run complete that left something open", async () => {
    const first = await openResults({ boxes: [{ ...done, error: changed }], results: { matched: false } });
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent(SHORT);
    expect(chip("Finished")).not.toBeInTheDocument();
    expect(chip("Needs your attention")).toBeInTheDocument(); // the word of a run that ended this way by itself
    expect(document.title).toBe("Needs your attention: alice@example.com - EMaigrator");
    expect(says(KEEP)).toBe(true);
    first.unmount();
    await openResults({ results: { matched: false } }); // no mailbox says why
    expect(says(KEEP)).toBe(true);
    cleanup();
    await openResults();
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy complete");
    expect(chip("Finished")).toBeInTheDocument();
    expect(page()).toContain("Only mail was copied.");
    expect(says(KEEP)).toBe(false);
  });

  it("says nothing good before the result is known, or when it cannot be read", async () => {
    const heading = () => screen.getByRole("heading", { level: 2 }).textContent;
    for (const [mode, what] of [["migrate", "Copy"], ["reconcile", "Check and repair"]] as const) {
      let answer: (result: Response) => void = () => {};
      const { asked } = await openResults({ job: { mode } }, { "GET /results": () => new Promise((resolve) => { answer = resolve; }) });
      const isUnknown = () => {
        expect(heading()).toBe(`${what} ended`);
        expect(chip("Finished")).not.toBeInTheDocument();
        expect(page()).not.toContain("Ended on"); // the job can be older than the last run
        expect(document.title).toBe(`${what} ended: alice@example.com - EMaigrator`);
      };
      isUnknown();
      await waitFor(() => expect(asked("GET /results")).toBe(1));
      answer(refusal(500, "INTERNAL", "Something went wrong on the server."));
      const again = await screen.findByRole("button", { name: "Try again" });
      isUnknown();
      await userEvent.click(again);
      isUnknown();
      await waitFor(() => expect(asked("GET /results")).toBe(2)); // before it, the answer would go to the first question
      answer(json(200, someResults()));
      await waitFor(() => expect(heading()).toBe(`${what} complete`));
      expect(chip("Finished")).toBeInTheDocument();
      await waitFor(() => expect(document.title).toBe(`${what} complete: alice@example.com - EMaigrator`)); // it follows the heading
      cleanup();
    }
  });

  it("fills the button that helps, and none when nothing is open", async () => {
    const ways: [Partial<Migration>, Partial<Results>, string | null][] = [
      [{}, { matched: false }, "Run a second pass"],
      [{}, { matched: null }, "Run a second pass"],
      [{ status: "Partial" }, { matched: false }, "Run a second pass"],
      [{}, { matched: false, folders: [aFolder({ destMissing: 1 })] }, "Check and repair"],
      [{}, {}, null],
      [{ status: "Cancelled" }, {}, null], // the cancel came too late
    ];
    for (const [job, results, name] of ways) {
      await openResults({ job, results });
      const filled = [job.status === "Cancelled" ? "Run again" : "Run a second pass", "Check and repair"].filter((label) => screen.getByRole("button", { name: label }).classList.contains("bg-primary"));
      expect(filled, JSON.stringify([job, results])).toEqual(name ? [name] : []);
      cleanup();
    }
  });

  it("says that only a part of the mail was to be copied, after each end", async () => {
    const PART = "Only a part of the mail is covered:";
    const ALONE = "This page says nothing about the rest.";
    for (const matched of [true, false, null]) {
      await openResults({
        job: { since: "2024-01-01T00:00:00Z", before: "2026-07-01T00:00:00Z", includeFolders: [["INBOX"], ["Projects", "2024"]], excludeFolders: [["Archive"]] },
        results: { matched },
      });
      expect(says(PART)).toBe(true);
      expect(points().slice(-4)).toEqual(["Only mail since 1 January 2024", "Only mail before 1 July 2026", "Only these folders: INBOX, Projects › 2024 (each with all subfolders)", "Not these folders: Archive (with all subfolders)"]);
      expect(screen.getByText("Not these folders: Archive (with all subfolders)").closest(".text-sm")).toBeNull();
      expect(says(ALONE)).toBe(!matched); // else the list says it
      expect(steps()).toEqual(matched ? [REST, DOMAIN, SAVE, PROOF] : null);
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
    expect(says(FALSE)).toBe(true);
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
    const more = ["b", "c", "d", "e", "f"].map((name) => ({ ...done, id: name, source: `${name}@old.com`, dest: `${name}@new.com` }));
    const all = "b@old.com, c@old.com, d@old.com and 2 more";
    const ONE = "Nothing was copied from b@old.com. This migration covers none of its folders.";
    const OTHER = "To copy its mail, choose other folders in a new migration.";
    const STAY = "Keep the old mailboxes for now.";
    await openResults({ job: batch, boxes: [done, more[0]] });
    expect(tick()).not.toBeNull();
    expect(says(`${ONE} Keep this mailbox for now. ${OTHER}`)).toBe(true);
    const isMarked = () => {
      const bold = screen.getByText("Nothing was copied from b@old.com.");
      return bold.tagName === "STRONG" && bold.closest("div")!.querySelector("svg.lucide-triangle-alert") !== null;
    };
    expect(isMarked()).toBe(true);
    cleanup();
    await openResults({ job: { ...batch, mailboxCount: 6 }, boxes: [done, ...more] });
    expect(says(`Nothing was copied from 5 mailboxes: ${all}. This migration covers none of their folders. Keep these mailboxes for now. To copy their mail, choose other folders in a new migration.`)).toBe(true);
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [done, { ...other, status: "Failed" }], results: { matched: null } });
    expect(page()).not.toContain("Nothing was copied from");
    cleanup();
    // Its only folder in scope came during the run, so another run copies it.
    await openResults({ job: batch, boxes: [done, { ...more[0], error: changed }], results: { matched: false } });
    expect(page()).not.toContain("Nothing was copied from");
    expect(page()).not.toContain("choose other folders");
    expect(says(`b@old.com: ${CHANGED} Choose Run a second pass to copy what is new there.`)).toBe(true);
    cleanup();
    // The box says already that they have to stay.
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [done, more[0]], results: { matched: false } });
    expect(page()).toContain(STAY);
    expect(says(`${ONE} ${OTHER}`)).toBe(true);
    cleanup();
    // Here it says that the others may go.
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [done, more[0]], results: { matched: false, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 }, failures: [tooLarge(1)] } });
    expect(page()).not.toContain(STAY);
    expect(says(`${ONE} Keep this mailbox for now. ${OTHER}`)).toBe(true);
    cleanup();
    // After the deletion only the numbers are left.
    const deleted: Partial<Migration> = { ...batch, dataDeletedAt: "2027-03-27T12:00:00Z" };
    const gone = more.map((row) => ({ ...row, total: 0, migrated: 0 }));
    const results = { matched: null, folders: [], checkedAt: null };
    await openResults({ job: deleted, boxes: [done, gone[0]], results });
    expect(says("Nothing was copied from b@old.com. This page can no longer tell why. Keep this mailbox for now.")).toBe(true);
    expect(isMarked()).toBe(true);
    cleanup();
    await openResults({ job: { ...deleted, mailboxCount: 6 }, boxes: [done, ...gone], results });
    expect(says(`Nothing was copied from 5 mailboxes: ${all}. This page can no longer tell why. Keep these mailboxes for now.`)).toBe(true);
    cleanup();
    await openResults({ job: { ...deleted, status: "Partial" }, boxes: [{ ...done, status: "Partial", error: lost }, gone[0]], results });
    expect(page()).toContain(STAY);
    expect(says("Nothing was copied from b@old.com. This page can no longer tell why.")).toBe(true);
    cleanup();
    await openResults({ job: deleted, boxes: [done, other], results });
    expect(page()).not.toContain("Nothing was copied from");
    cleanup();
    await openResults({ job: deleted, boxes: gone.slice(0, 2), results: { ...results, counts: { total: 0, migrated: 0, skipped: 0, failed: 0 } } });
    expect(page()).not.toContain("Nothing was copied from"); // the heading says it
  });

  it("shows how the job is now after a refused start", async () => {
    const { asked } = await openResults({}, {
      "POST /rerun": (save) => {
        save({ dataDeletedAt: "2027-03-27T12:00:00Z" });
        return refusal(409, "DATA_DELETED", "The records of this migration were deleted.");
      },
    });
    const before = asked("GET /results");
    await userEvent.click(screen.getByRole("button", { name: "Run a second pass" }));
    expect(await screen.findByRole("heading", { name: "Copy more mail" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Run again|Run a second pass|Check and repair/ })).not.toBeInTheDocument();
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
    expect(says(`${CHANGED} ${MOVED}`)).toBe(true);
    expect(says(NULL)).toBe(true); // beside another fact it is only a reason
  });

  it("does not speak of the scope when a run failed before it saw a folder", async () => {
    await openResults({ job: { status: "Failed" }, boxes: [{ ...done, status: "Failed" }], results: { matched: null, folders: [] } });
    expect(says(STOPPED)).toBe(true);
    expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Copy failed");
    expect(screen.getByRole("button", { name: "Run again" })).toHaveClass("bg-primary");
  });

  it("knows that the passwords went when the run ended on this page", async () => {
    const { save, status } = await openResults({ job: { ...batch, status: "Running", finishedAt: null }, boxes: [done, other] });
    save({ status: "Partial", finishedAt: "2026-12-27T12:00:00Z", connections: noSecret });
    status("Partial");
    // Without a try first, which the server would refuse.
    for (const name of ["Run a second pass", "Check and repair"]) {
      await waitFor(() => expect(screen.getByRole("button", { name })).toHaveAttribute("aria-expanded", "false"));
    }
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
    expect(screen.getByRole("button", { name: status === "Partial" || status === "Completed" ? "Run a second pass" : "Run again" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Check and repair" })).toBeInTheDocument();
  });

  it.each<[Partial<Migration>, boolean]>([
    [{ mode: "migrate", status: "Partial" }, false], [{ mode: "reconcile", status: "Partial" }, true], [{ mode: "reconcile", status: "Completed" }, false],
    [{ mode: "migrate", status: "Partial", before: LAST }, false], // the last day is still to come
  ])("says what Run again will do, by the rule of the server: %j", async (job, goesOn) => {
    await openResults({ job, results: { matched: false } });
    const isCopy = job.mode === "migrate";
    const text = `Recommended now${isCopy ? ", and again in step 6" : ""}. ${isCopy ? "A second pass" : "Run again"} copies new mail and tries failed messages once more.`;
    expect(says(goesOn ? `${text} It goes on with the check and repair.` : text)).toBe(true);
  });

  it("says what Run again is for in each state", async () => {
    const day = { before: "2026-07-01T00:00:00Z" };
    const OUTSIDE = "Mail from 1 July 2026 on is outside this migration.";
    // Over by now, and not yet when the run began.
    const later = { before: ended.finishedAt };
    const NEW = "A second pass copies what is new from before 27 December 2026";
    const partial = { status: "Partial" as const };
    const large: Partial<Results> = { matched: false, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 }, failures: [tooLarge(1)] };
    const virus = anExplained({ code: "GRAPH_VIRUS_FOUND", detail: "graph:500:ErrorVirusDetected" });
    const hand: Partial<Results> = { matched: false, counts: { total: 10, migrated: 8, skipped: 0, failed: 2 }, failures: [tooLarge(1), { error: virus, count: 1 }] };
    const BOTH = "A second pass copies new mail and tries failed messages once more.";
    const REST_OF_IT = "A second pass copies the mail that was not copied yet and tries failed messages once more.";
    const ways: [string, Parameters<typeof openResults>[0]][] = [
      [BOTH, {}],
      [`Recommended now, and again in step 6. ${REST_OF_IT}`, { job: partial, results: { matched: null } }],
      // The steps say what copies the newer mail, and it is not this button.
      ["Recommended now. A second pass copies the mail from before 1 July 2026 that was not copied yet and tries failed messages once more.", { job: { ...partial, ...day }, results: { matched: null } }],
      ["A second pass copies new mail.", { job: partial, results: large }],
      // Another run can copy the other one after all.
      [BOTH, { job: partial, results: hand }],
      ["A second pass tries failed messages once more.", { job: { ...partial, ...day }, results: large }],
      ["A second pass tries failed messages once more.", { job: { ...partial, ...day }, results: hand }],
      ["There is nothing more to copy now.", { job: { ...batch, ...day }, boxes: [{ ...done, dest: "c@new.com" }, { ...other, dest: "c@new.com" }] }],
      [`${NEW} and tries failed messages once more.`, { job: { ...partial, ...later }, results: hand }],
      [`${NEW}.`, { job: { ...partial, ...later }, results: large }],
      [`${NEW} and tries failed messages once more.`, { job: later }],
      ["There is nothing more to copy now.", { job: day }],
      ["Recommended now. A second pass tries failed messages once more.", { job: { ...partial, ...day }, results: { matched: false } }],
      ["Recommended now. A second pass copies what is new from before 1 July 2026 and tries failed messages once more.", { job: { ...partial, ...day }, boxes: [{ ...done, status: "Partial", error: changed }], results: { matched: false } }],
      // Without the card nothing else names the newer mail.
      [`Run again copies what is new from before 27 December 2026 and tries failed messages once more. Mail from 27 December 2026 on is outside this migration.`, { job: { ...later, mode: "reconcile" } }],
      [`There is nothing more to copy now. ${OUTSIDE}`, { job: { ...day, mode: "reconcile" } }],
    ];
    for (const [text, state] of ways) {
      await openResults(state);
      expect(screen.getByRole("button", { name: /^(Run a second pass|Run again)$/ }), JSON.stringify(state)).toHaveAccessibleDescription(text);
      cleanup();
    }
  });

  it("names first what a person has to do before a new run helps", async () => {
    const stopped = (suggestion: string) => [{ ...done, status: "Failed" as const, error: { ...refused, suggestion } }];
    for (const [suggestion, isFirst] of [
      ["Look for the folder of this name. Rename it there, then run again.", true], ["Check the username and the password.", true],
      ["Check the address and that the user has a licence with a mailbox. If only some messages failed, run the migration again instead. If the same message fails again, copy it by hand.", true],
      ["Try again. If it happens again, report the problem with this code.", false], // an unknown code
      ["Run again. If it fails again, report it.", false], ["Use Check and repair.", false], ["If this goes on, check the host name.", false], ["Nothing to do. The run waits.", false],
    ] as const) {
      await openResults({ job: { status: "Failed" }, boxes: stopped(suggestion), results: { matched: null, folders: [] } });
      const first = isFirst ? "First do what stands under What went wrong. Then use Run again." : "Recommended now.";
      expect(screen.getByRole("button", { name: "Run again" }), suggestion).toHaveAccessibleDescription(`${first} Run again copies the mail that was not copied yet and tries failed messages once more.`);
      cleanup();
    }
  });

  it("names the password first when a refused sign-in is all that is wrong", async () => {
    const { from, to } = ready.connections!;
    const check = (code: string, suggestion = "Check it.") => ({ ...done, status: "Failed" as const, error: anExplained({ code, detail: code, suggestion }) });
    const key = { ...to!, provider: "gmail" as const, auth: "GmailServiceAccountDwd" as const };
    const WRONG = "First do what stands under What went wrong. Then use Run again.";
    const ways: [string, MailboxProgress[], Migration["connections"]?][] = [
      ["Use Run again and enter the right password.", [check("IMAP_AUTH_FAILED")]],
      ["Use Run again and enter the right client secret.", [check("GRAPH_SIGN_IN_REFUSED")]],
      ["Use Run again and enter the right service account key.", [check("GMAIL_ADDRESS_OR_KEY_REFUSED")], { from, to: key }],
      ["Use Run again and enter the right password and client secret.", [check("IMAP_AUTH_FAILED"), { ...check("GRAPH_SIGN_IN_REFUSED"), id: "b2" }]],
      // Two reasons, and one kind of secret.
      ["Use Run again and enter the right password.", [check("IMAP_AUTH_FAILED"), { ...check("IMAP_AUTH_FAILED"), id: "b2", error: { ...check("IMAP_AUTH_FAILED").error, detail: "imap:another" } }]],
      // Beside a refusal that is over by itself.
      ["Use Run again and enter the right password.", [check("IMAP_AUTH_FAILED"), { ...check("IMAP_UNAVAILABLE", "If this goes on, check the host name."), id: "b2" }]],
      [WRONG, [check("IMAP_AUTH_FAILED"), { ...check("GRAPH_MAILBOX_FULL"), id: "b2" }]],
      [WRONG, [check("IMAP_AUTH_FAILED")], { from: { ...from!, auth: "WorkMailImpersonation" }, to }], // it has no field
    ];
    for (const [lead, boxes, connections] of ways) {
      await openResults({ job: { status: "Failed", ...(boxes.length > 1 ? { isBatch: true, mailboxCount: 2 } : {}), ...(connections ? { connections } : {}) }, boxes, results: { matched: null, folders: [] } });
      expect(screen.getByRole("button", { name: "Run again" })).toHaveAccessibleDescription(`${lead} Run again copies the mail that was not copied yet and tries failed messages once more.`);
      cleanup();
    }
  });

  it("says for how many mailboxes the run stopped", async () => {
    const failed = { ...done, status: "Failed" as const, error: denied };
    const NOT_BEGUN = { ...failed, startedAt: null };
    const of = (...boxes: MailboxProgress[]) => boxes.map((box, i) => ({ ...box, id: `m${i}`, source: `m${i}@old.com`, dest: `m${i}@new.com` }));
    for (const [status, boxes, text] of [
      ["Partial", of(done, failed), "Not complete: the run stopped before its end for 1 mailbox."],
      ["Failed", of(failed, failed), "Not complete: the run stopped before its end for 2 mailboxes."],
      ["Cancelled", of(failed, { ...failed, status: "Cancelled" }, done), "Not complete: the run stopped before its end for 2 mailboxes."],
      ["Partial", of(done, failed, NOT_BEGUN), "Not complete: the run stopped before its end for 1 mailbox."], // a reason names the other one
      ["Partial", of(done, NOT_BEGUN), STOPPED],
      ["Failed", of(failed), STOPPED],
      ["Partial", of(done, done), NULL],
    ] as const) {
      await openResults({ job: { ...(boxes.length > 1 ? batch : {}), mailboxCount: boxes.length, status }, boxes, results: { matched: null } });
      expect(says(text), `${status} ${text}`).toBe(true);
      cleanup();
    }
  });

  it("api_new_15_a_failed_rerun_says_why", async () => {
    const { sent } = await openResults({}, { "POST /rerun": () => refusal(409, "INVALID_STATE", "This job is Running.") });
    const button = screen.getByRole("button", { name: "Run a second pass" });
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
    expect(screen.queryByRole("button", { name: /Run again|Run a second pass/ })).not.toBeInTheDocument();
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
    expect(screen.queryByRole("button", { name: /Run again|Run a second pass|Check and repair/ })).not.toBeInTheDocument();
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
    expect(document.title).toBe("Needs your attention: alice@example.com - EMaigrator");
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

  it("offers both reports, and says what they prove and when the records go", async () => {
    const DAY = "Download it before 27 March 2099.";
    const PROVES = "Your proof of what was copied: the numbers of each folder on both sides. The report does not list single messages.";
    const SIDES = "The report has the result of this run and the numbers of each folder on both sides. It does not list single messages.";
    const PART = "The report has the result of this run and the numbers of each folder that was compared. It does not list single messages.";
    const NEXT = "After the next run, download a new report.";
    await openResults();
    expect(screen.getByRole("heading", { name: "Download the report" }).compareDocumentPosition(screen.getByRole("heading", { name: "Message log" }))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.getByRole("link", { name: "Report as a table (CSV)" })).toHaveAttribute("href", `/api/v1/migrations/${id}/report?format=csv`);
    expect(screen.getByRole("link", { name: "Report to print (PDF)" })).toHaveAttribute("href", `/api/v1/migrations/${id}/report?format=pdf`);
    // Without it a refused download takes the place of the page.
    for (const link of within(section("Download the report")).getAllByRole("link")) expect(link).toHaveAttribute("download", "");
    // The one that a person reads first.
    expect(within(section("Download the report")).getAllByRole("link").map(({ textContent }) => textContent!.trim())).toEqual(["Report to print (PDF)", "Report as a table (CSV)"]);
    expect(says(PROVES)).toBe(true);
    expect(says(DAY)).toBe(true);
    cleanup();
    for (const logDeletesAt of [null, "2026-01-01T12:00:00Z"]) { // the day is over, and the server has not come to it yet
      await openResults({ results: { logDeletesAt } });
      expect(page()).not.toMatch(/Download it (before|today)/);
      expect(steps()!.at(-1)).toBe("Download the report as your proof.");
      cleanup();
    }
    const tooBig: Partial<Results> = { matched: false, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 }, failures: [tooLarge(1)] };
    const ways: [Partial<Migration>, Partial<Results>, string][] = [
      [{}, tooBig, PROVES],
      [{}, { matched: false }, `${SIDES} ${NEXT}`],
      [{}, { matched: null }, `${PART} ${NEXT}`],
      [{ ...batch, connections: noSecret }, { matched: false }, `${SIDES} ${NEXT}`],
    ];
    for (const [job, results, text] of ways) {
      await openResults({ job: { status: results.folders ? "Completed" : "Partial", ...job }, results });
      expect(says(text), text).toBe(true);
      expect(says(DAY)).toBe(true);
      cleanup();
    }
  });

  it("does not name a day that is today as if it were over", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, now: new Date(2027, 2, 27, 9) });
    await openResults({ results: { logDeletesAt: new Date(2027, 2, 27, 17).toISOString() } });
    expect(says("Download it today. The message log and the folder numbers are deleted here today.")).toBe(true);
    expect(steps()!.at(-1)).toBe("Download the report as your proof, today.");
  });

  it("says what to do before the old mailbox goes, one step for each line", async () => {
    const [AGAINS, THEIRS] = [AGAIN, SAVE].map((text) => text.replace("mailbox", "mailboxes"));
    await openResults();
    expect(says("Before you delete the old mailbox:")).toBe(true);
    expect(steps()).toEqual([DOMAIN, AGAIN, SAVE, PROOF]);
    // On paper nobody can press.
    const onPaper = [...box().querySelectorAll("ol > li")].filter((item) => !item.matches(".print\\:hidden")).map((item) => item.textContent);
    expect(onPaper).toEqual([DOMAIN, SAVE]);
    expect(within(box()).getByRole("link", { name: "How to switch to the new mailbox" }).closest(".print\\:hidden")).toHaveTextContent(/^The steps are under How to switch to the new mailbox\.$/);
    await userEvent.click(within(box()).getByRole("link", { name: "How to switch to the new mailbox" }));
    expect(screen.getByRole("heading", { name: "How to switch to the new mailbox" })).toHaveFocus();
    await userEvent.click(within(box()).getByRole("link", { name: "Download the report" }));
    expect(screen.getByRole("heading", { name: "Download the report" })).toHaveFocus();
    cleanup();
    await openResults({ job: batch, boxes: [done, other] });
    expect(says("Before you delete the old mailboxes:")).toBe(true);
    expect(steps()).toEqual([DOMAINS, AGAINS, THEIRS, PROOF]);
    cleanup();
    await openResults({ job: { ...batch, connections: noSecret }, boxes: [done, other] });
    expect(steps()).toEqual([DOMAINS, AGAINS, THEIRS, PROOF]);
    cleanup();
    await openResults({ job: { ...batch, since: "2024-01-01T00:00:00Z" }, boxes: [done, other] });
    expect(steps()).toEqual([REST.replace("its", "their"), DOMAINS, AGAINS, THEIRS, PROOF]);
    cleanup();
    // New mail is not older than the limit, so no run copies it.
    await openResults({ job: { before: "2026-07-01T00:00:00Z" } });
    expect(steps()).toEqual([REST, DOMAIN, SAVE, PROOF]);
    expect(box().textContent.indexOf("Only mail before")).toBeLessThan(box().textContent.indexOf("Before you delete"));
    cleanup();
    for (const job of [{ since: "2024-01-01T00:00:00Z" }, { before: LAST }]) { // a first day, or a last one that is still to come
      await openResults({ job });
      expect(steps()).toEqual([REST, DOMAIN, AGAIN, SAVE, PROOF]);
      cleanup();
    }
    for (const matched of [false, null]) {
      await openResults({ results: { matched } });
      expect(steps()).toBeNull();
      expect(page()).not.toContain("Before you delete");
      cleanup();
    }
  });

  it("counts a last day only when it was over before the run began", async () => {
    const checkedAt = ended.finishedAt!;
    const ways: [string, boolean][] = [
      [LAST, false], [ended.finishedAt!, false],
      ["2026-12-27T10:11:00Z", false], // a folder that was compared before it can have got mail since
      [START, true], ["2026-07-01T00:00:00Z", true],
    ];
    for (const [before, isOver] of ways) {
      await openResults({ job: { before }, results: { checkedAt } });
      const anew = before === LAST ? AGAIN : "If the old mailbox has mail from 27 December 2026 on, start a new migration for it. This one copies only mail from before that day.";
      expect(steps(), before).toEqual(isOver ? [REST, DOMAIN, SAVE, PROOF] : [REST, DOMAIN, anew, SAVE, PROOF]);
      expect(screen.getByText(/Mail that reached the old mailbox later/).matches(".hidden"), before).toBe(!isOver);
      expect(page().includes("There is nothing more to copy now."), before).toBe(isOver);
      expect(page(), before).not.toContain("on is outside this migration."); // the note in the card says it
      cleanup();
    }
    await openResults({ job: { ...batch, before: ended.finishedAt }, boxes: [done, other], results: { checkedAt } });
    expect(steps()).toContain("If the old mailboxes have mail from 27 December 2026 on, start a new migration for it. This one copies only mail from before that day.");
  });

  describe("messages to compare by hand", () => {
    const same = anExplained({ code: "SAME_MESSAGE_ID", detail: "engine:same-message-id", diagnosis: "Nobody can tell.", suggestion: "Compare the messages." });
    /** In the step, once: the page cannot see that somebody did it. */
    const HOW = (them: string) => `How to compare ${them}. If nothing is missing, this point is done. The page cannot see this, so its warning stays.`;
    const DONE = (them: string) => `When you have compared ${them} and nothing is missing, this point is done. ${STAYS}`;
    /** `n` to compare, `large` too large and `more` that failed for another reason, all in one folder. */
    const some = (n: number, large = 0, more = 0, change?: Partial<Results>): Partial<Results> => {
      const failed = n + large + more;
      return {
        matched: false, counts: { total: 10, migrated: 10 - failed, skipped: 0, failed }, folders: [aFolder({ migrated: 10 - failed, failed, toCompare: n, destFound: 10 - failed })],
        failures: [{ error: same, count: n }, ...(large ? [tooLarge(large)] : []), ...(more ? [{ error: refused, count: more }] : [])], ...change,
      };
    };
    const partial: Partial<Migration> = { status: "Partial", mode: "reconcile" };

    it("are not called failed copies, and have an end of their own", async () => {
      await openResults({ job: partial, results: some(3), boxes: [{ ...done, status: "Partial", failed: 3 }] });
      expect(says("Not complete: 3 messages to compare by hand.")).toBe(true);
      expect(page()).not.toMatch(/could not be copied|Why messages failed/);
      expect(numbers()).toMatchObject({ Failed: "0", "To compare by hand": "3" });
      expect(cells("INBOX").at(-1)).toBe("0");
      expect(row("INBOX")).toHaveTextContent("3 messages to compare by hand");
      expect(says("Keep the old mailbox until you have done these steps:")).toBe(true);
      expect(steps()![0]).toBe(`Compare the 3 messages by hand. ${HOW("them")}`);
      expect(section("Messages to compare by hand")).toHaveTextContent(`3 messages with this problem: Nobody can tell.Compare the messages.`);
      expect(page().split("this point is done")).toHaveLength(2);
      expect(section("Messages to compare by hand")).toHaveTextContent("The message log names the folder and the date of each message. The date is the day on which the message arrived in the old mailbox. Open this folder in both mailboxes and look for mail of this day. The Message-ID is a code that each message carries. Many mail programs show it in the details or the source of a message.");
      // A new run ends the same way.
      expect(isFilled(screen.getByRole("button", { name: "Run again" }))).toBe(false);
      await userEvent.click(screen.getByRole("link", { name: "How to compare them" }));
      expect(screen.getByRole("heading", { name: "Messages to compare by hand" })).toHaveFocus();
      cleanup();
      await openResults({ job: partial, results: some(1) });
      expect(says("Not complete: 1 message to compare by hand.")).toBe(true);
      expect(steps()![0]).toBe(`Compare the message by hand. ${HOW("it")}`);
    });

    it("stand apart from those that failed", async () => {
      await openResults({ job: partial, results: some(2, 1) });
      expect(says("Not complete: 1 message was too large to copy. 2 messages to compare by hand.")).toBe(true);
      expect(steps()!.slice(0, 2)).toEqual([ONE_LARGE, `Compare the 2 messages by hand. ${HOW("them")}`]);
      cleanup();
      await openResults({ job: { ...batch, ...partial }, results: some(2, 0, 4), boxes: [{ ...done, failed: 6 }, other] });
      expect(says("Not complete: 4 messages could not be copied. 2 messages to compare by hand.")).toBe(true);
      expect(points()).toEqual([
        "The messages that could not be copied are from a@old.com. The section Why messages failed says what to do about them.",
        `The messages to compare by hand are from a@old.com. The section Messages to compare by hand says how to compare them. ${DONE("them")}`,
      ]);
      expect(steps()).toBeNull();
      expect(section("Why messages failed")).not.toHaveTextContent("Nobody can tell.");
      expect(screen.getByRole("checkbox", { name: "Only failed messages and messages to compare" })).toBeInTheDocument();
      cleanup();
      // Another mailbox has the failed one.
      const folders = [aFolder({ failed: 1, toCompare: 1 }), aFolder({ mailboxId: "b2", failed: 1 })];
      await openResults({ job: { ...batch, ...partial }, results: some(1, 0, 1, { folders }), boxes: [{ ...done, failed: 1 }, { ...other, failed: 1 }] });
      expect(points()[0]).toBe("The message that could not be copied is from b@old.com. The section Why messages failed says what to do about it.");
      expect(points()[1]).toMatch(/^The message to compare by hand is from a@old\.com\./);
    });

    it("wait while other messages are missing: the way leads to Check and repair first", async () => {
      await openResults({ job: partial, results: some(3, 0, 0, { folders: [aFolder({ failed: 3, toCompare: 3, destFound: 6, destMissing: 1 })] }) });
      await userEvent.click(screen.getByRole("link", { name: "See what to do next" }));
      expect(screen.getByRole("heading", { name: "Run it again" })).toHaveFocus();
    });

    it("have a word of their own in the log", async () => {
      const entry: AuditEntry = { id: "1", mailboxId: "b1", subject: null, messageId: "x@old.com", date: null, sourceFolder: ["INBOX"], destFolder: ["INBOX"], status: "Failed", sizeBytes: 1, error: same };
      await openResults({ job: partial, results: some(1) }, { "GET /audit": () => json(200, { items: [entry], nextAfter: null }) });
      expect(await screen.findByRole("cell", { name: /^To compare by hand/ })).toHaveTextContent("Nobody can tell.");
      cleanup();
      // Beside its subject too: the advice speaks of this code.
      await openResults({ job: { ...partial, storeSubjects: true }, results: some(1) }, { "GET /audit": () => json(200, { items: [{ ...entry, subject: "Offer" }], nextAfter: null }) });
      expect((await screen.findByText("Offer")).closest("th")).toHaveTextContent("x@old.com");
    });

    it("are not told apart after the deletion", async () => {
      await openResults({ job: { ...partial, dataDeletedAt: "2027-03-27T12:00:00Z" }, results: { matched: null, folders: [], failures: [], counts: { total: 10, migrated: 7, skipped: 0, failed: 3 } } });
      expect(numbers()).toMatchObject({ "Failed or to compare": "3" });
      cleanup();
      // A copy has nothing to compare.
      await openResults({ job: { status: "Partial", dataDeletedAt: "2027-03-27T12:00:00Z" }, results: { matched: null, folders: [], failures: [], counts: { total: 10, migrated: 7, skipped: 0, failed: 3 } } });
      expect(numbers()).toMatchObject({ Failed: "3" });
    });
  });

  it("says when a message that no other run can copy is done with", async () => {
    const virus = anExplained({ code: "GRAPH_VIRUS_FOUND", detail: "graph:400:ErrorVirusDetected", diagnosis: "It has a virus.", suggestion: "Leave the message out." });
    const results = (n: number, ...failures: Results["failures"]): Partial<Results> => ({ matched: false, counts: { total: 10, migrated: 10 - n, skipped: 0, failed: n }, failures });
    const reasons = () => within(section("Why messages failed")).getAllByRole("listitem").map((entry) => entry.textContent!.includes(HANDLED));
    const WHAT = "The section Why messages failed says what to do about";
    const ALSO: [Results["failures"], number][] = [[[{ error: virus, count: 2 }], 2], [[{ error: virus, count: 1 }, tooLarge(2)], 3]];
    for (const [failures, n] of ALSO) {
      await openResults({ job: { status: "Partial" }, results: results(n, ...failures) });
      expect(says(`Not complete: ${n} messages could not be copied.`)).toBe(true);
      expect(points()).toEqual([]);
      expect(steps()).toEqual([`${WHAT} the ${n} messages that could not be copied. ${FOLLOWED(n)}`, DOMAIN, AGAIN, SAVE, PROOF]);
      // A new run ends the same way.
      expect(page()).not.toMatch(/Keep the old mailbox for now|Recommended now|copied them by hand/);
      expect(screen.queryAllByRole("button").filter(isFilled)).toEqual([]);
      expect(reasons()).toEqual(failures.map(() => true));
      expect(section("Why messages failed")).toHaveTextContent(`It has a virus.Leave the message out.${HANDLED}`);
      cleanup();
    }
    await openResults({ job: { status: "Partial" }, results: results(1, { error: virus, count: 1 }) });
    expect(says("Not complete: 1 message could not be copied.")).toBe(true);
    expect(steps()![0]).toBe(`${WHAT} the message that could not be copied. ${FOLLOWED(1)}`);
    await userEvent.click(within(box()).getByRole("link", { name: "Why messages failed" }));
    expect(screen.getByRole("heading", { name: "Why messages failed" })).toHaveFocus();
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [{ ...done, failed: 2 }, other], results: results(2, { error: virus, count: 2 }) });
    expect(steps()![0]).toBe(`${WHAT} the 2 messages that could not be copied. They are from a@old.com. ${FOLLOWED(2)}`);
    cleanup();
    // Something else is open, so a new run comes first.
    for (const n of [2, 1]) {
      await openResults({ job: { status: "Partial" }, results: { ...results(n, { error: virus, count: n }), folders: [aFolder({ destMissing: 1 })] } });
      expect(points()[0]).toBe(`${WHAT} the ${n === 1 ? "message" : "2 messages"} that could not be copied. ${FOLLOWED(n)}`);
      expect(steps()).toBeNull();
      cleanup();
    }
    // Another run can copy the other one, so only the entry can say it.
    await openResults({ job: { status: "Partial" }, results: results(3, { error: virus, count: 1 }, { error: refused, count: 1 }, tooLarge(1)) });
    expect(points()).toEqual(["The section Why messages failed says what to do about the 3 messages that could not be copied."]);
    expect(reasons()).toEqual([true, false, true]);
  });

  it("tells when the only open points are messages that are too large", async () => {
    const NEVER = "Another run does not help here.";
    const RAISED = "Another run does not help here, unless the size limit of the new mailbox was raised.";
    const failed = (n: number, change: Partial<Results> = {}): Partial<Results> => ({ matched: false, counts: { total: 10, migrated: 10 - n, skipped: 0, failed: n }, ...change });
    const large = [
      tooLarge(1), tooLarge(1, "IMAP_MESSAGE_TOO_LARGE"), tooLarge(1, "GRAPH_SIGNED_MESSAGE_TOO_LARGE"),
      { error: anExplained({ code: "GRAPH_MESSAGE_TOO_LARGE", detail: "graph:too-large" }), count: 1 }, // over the limit that nobody can raise
    ];
    const filled = () => screen.queryAllByRole("button").filter(isFilled).map(({ textContent }) => textContent);
    await openResults({ job: { status: "Partial" }, results: failed(4, { failures: large }) });
    expect(steps()).toEqual([LARGE, DOMAIN, AGAIN, SAVE, PROOF]);
    expect(says("Not complete: 4 messages were too large to copy.")).toBe(true);
    expect(points()).toEqual([]);
    expect(page()).not.toMatch(/Keep the old mailbox for now|Before you delete|See what to do next|Recommended now/);
    const until = screen.getByText("Keep the old mailbox until you have done these steps:");
    expect([until.tagName, until.closest("div")!.contains(box().querySelector("ol"))]).toEqual(["STRONG", true]);
    expect(filled()).toEqual([]);
    expect(screen.getAllByText(/^Another run does not help here/).map((text) => text.textContent)).toEqual([RAISED, NEVER, NEVER, NEVER]);
    expect(section("Why messages failed")).toHaveTextContent(`${large[0].error.suggestion}${HANDLED}${RAISED}`);
    await userEvent.click(screen.getByRole("button", { name: "See which ones" }));
    expect(screen.getByRole("heading", { name: "Message log" })).toHaveFocus();
    expect(screen.getByRole("checkbox", { name: "Only failed messages" })).toBeChecked();
    cleanup();
    await openResults({ job: { status: "Partial", before: "2026-07-01T00:00:00Z" }, results: failed(1, { failures: [tooLarge(1)] }) });
    expect(steps()).toEqual([ONE_LARGE, REST, DOMAIN, SAVE, PROOF]);
    expect(points()).toEqual(["Only mail before 1 July 2026"]);
    cleanup();
    // Something else is open too, or the reasons do not cover every failure.
    const more: [Partial<Results>, MailboxProgress][] = [
      [failed(5, { failures: large }), done],
      [failed(5, { failures: [...large, { error: refused, count: 1 }] }), done],
      [failed(4, { failures: large, folders: [aFolder({ destMissing: 1 })] }), done],
      [failed(4, { failures: large, matched: null }), done],
      [failed(4, { failures: large }), { ...done, error: changed }],
    ];
    for (const [results, box] of more) {
      await openResults({ job: { status: "Partial" }, boxes: [box], results });
      expect(says(KEEP), JSON.stringify(results)).toBe(true);
      expect(filled()).toHaveLength(1);
      expect(page()).toContain(NEVER);
      expect(steps()).toBeNull();
      expect(points().includes(`The messages that could not be copied are too large. The section Why messages failed says what to do about them. ${FOLLOWED(4)}`)).toBe(results.counts!.failed === 4);
      cleanup();
    }
    await openResults({ job: { ...batch, status: "Partial", connections: noSecret }, boxes: [{ ...done, failed: 1 }, other], results: failed(1, { failures: [tooLarge(1)] }) });
    expect(screen.getByText("Keep the old mailboxes until you have done these steps:")).toBeInTheDocument();
    expect(steps()).toEqual([ONE_LARGE.replace("See", "It is from a@old.com. See"), DOMAINS, AGAIN.replace("mailbox", "mailboxes"), SAVE.replace("mailbox", "mailboxes"), PROOF]);
    expect(says(RAISED)).toBe(true);
    expect(section("Why messages failed")).toHaveTextContent(tooLarge(1).error.suggestion);
    expect(isFilled(screen.getByRole("button", { name: "Run a second pass" }))).toBe(false);
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [{ ...done, failed: 1 }, { ...other, failed: 1 }], results: failed(2, { failures: [tooLarge(2)] }) });
    expect(steps()![0]).toBe(LARGE.replace("See", "They are from a@old.com, b@old.com. See"));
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

  it("says how to change a sign-in that was refused, for each kind of mail server", async () => {
    const PASSWORD = "You can enter a new password with Run again. To change the username or the region, start a new migration.";
    const again = (secret: string) => `You can enter the ${secret} again with Run again. To change anything else of the connection, start a new migration.`;
    const { from, to } = ready.connections!;
    const gmail = { ...to!, provider: "gmail" as const, auth: "GmailServiceAccountDwd" as const };
    const error = (code: string) => anExplained({ code, detail: code, diagnosis: "Refused.", suggestion: "Check it.", helpUrl });
    const ways: [string, string, NonNullable<Migration["connections"]["to"]>][] = [
      ["IMAP_AUTH_FAILED", PASSWORD, to!],
      ["GRAPH_SIGN_IN_REFUSED", again("client secret"), to!],
      ["GMAIL_ADDRESS_OR_KEY_REFUSED", again("service account key"), gmail],
    ];
    for (const [code, text, dest] of ways) {
      const boxes = [{ ...done, status: "Failed" as const, error: error(code) }];
      for (const hasSecret of [true, false]) { // Run again has a field for it in both cases
        await openResults({ job: { status: "Failed", connections: { from: { ...from!, hasSecret }, to: { ...dest, hasSecret } } }, boxes, results: { matched: null, folders: [] } });
        expect(says(text), code).toBe(true);
        const card = section("What went wrong");
        expect(within(card).getByRole("link", { name: "start a new migration" })).toHaveAttribute("href", "/migrations/new");
        expect(card.textContent.indexOf("You can enter")).toBeLessThan(card.textContent.indexOf("Read the guide"));
        expect(isFilled(screen.getByRole("button", { name: "Run again" }))).toBe(true);
        cleanup();
      }
    }
    // The run helps the other mailbox.
    const mixed = [{ ...done, status: "Failed" as const, error: error("IMAP_AUTH_FAILED") }, { ...other, status: "Partial" as const, error: refused }];
    await openResults({ job: { ...batch, status: "Partial" }, boxes: mixed, results: { matched: null } });
    expect(says(PASSWORD.replace("Run again", "Run a second pass"))).toBe(true);
    expect(isFilled(screen.getByRole("button", { name: "Run a second pass" }))).toBe(true);
    cleanup();
    const both = [mixed[0], { ...other, status: "Failed" as const, error: mixed[0].error }];
    await openResults({ job: { ...batch, status: "Failed" }, boxes: both, results: { matched: null, folders: [] } });
    expect(says(PASSWORD)).toBe(true);
    cleanup();
    // But they share the app of Microsoft 365.
    const app = both.map((box) => ({ ...box, error: error("GRAPH_SIGN_IN_REFUSED") }));
    await openResults({ job: { ...batch, status: "Failed" }, boxes: app, results: { matched: null, folders: [] } });
    expect(says(again("client secret"))).toBe(true);
    cleanup();
    await openResults({ job: { status: "Failed", connections: { from, to: from } }, boxes: [mixed[0]], results: { matched: null, folders: [] } });
    expect(says(PASSWORD)).toBe(true);
    cleanup();
    // Stored, while the one of the other side is gone.
    await openResults({ job: { status: "Failed", connections: noSecret }, boxes: [{ ...done, status: "Failed", error: error("GRAPH_SIGN_IN_REFUSED") }], results: { matched: null, folders: [] } });
    expect(says(again("client secret"))).toBe(true);
    cleanup();
    await openResults({
      job: { status: "Failed", dataDeletedAt: "2027-03-27T12:00:00Z" }, boxes: [{ ...done, status: "Failed", error: error("GRAPH_SIGN_IN_REFUSED") }, other], results: { matched: null, folders: [] },
    });
    expect(page()).not.toMatch(/Run again|Run a second pass|Check the user/);
    cleanup();
    // In a batch the fields of Run again are for all mailboxes.
    await openResults({ job: { ...batch, status: "Failed", connections: noSecret }, boxes: both, results: { matched: null, folders: [] } });
    expect(says(PASSWORD)).toBe(true);
  });

  it("names the mailboxes whose copies are missing", async () => {
    const folders = [aFolder({ destMissing: 2 }), aFolder({ source: ["Sent"], dest: ["Sent"], destMissing: 1 }), aFolder({ mailboxId: "b2" })];
    await openResults({ job: { ...batch, status: "Partial" }, boxes: [done, other], results: { matched: false, folders } });
    expect(points()).toEqual([`The missing messages are from a@old.com. Check and repair copies them again.${ON_PURPOSE}`]);
  });

  it("names the first reasons in the box, and says that there are more", async () => {
    const reason = (nr: number) => anExplained({ code: `R${nr}`, detail: `r${nr}`, diagnosis: `Reason ${nr}.` });
    const boxes = (n: number) => Array.from({ length: n }, (_, i) => ({ ...done, id: `m${i}`, source: `m${i}@old.com`, dest: `m${i}@new.com`, status: "Failed" as const, error: reason(i) }));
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
    expect(says("Not complete: 1 old mailbox changed during the run.")).toBe(true);
    expect(points()).toEqual([`a@old.com: ${CHANGED} ${MOVED}`]);
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes: boxes.map((box) => ({ ...box, error: changed })), results: { matched: false } });
    expect(says("Not complete: 2 old mailboxes changed during the run.")).toBe(true);
    expect(points()).toEqual([`a@old.com, b@old.com: ${CHANGED} ${MOVED}`]);
    cleanup();
    await openResults({ job: { ...batch, status: "Partial" }, boxes, results: { matched: false, folders: [aFolder({ destMissing: 1 })] } });
    expect(points()[1]).toBe(`a@old.com: ${CHANGED} Check and repair copies what is new there too.`);
    expect(points().join()).not.toMatch(/Run again|Run a second pass/); // two orders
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
    for (const element of [section("What to do next"), section("Download the report"), screen.getByRole("searchbox"), screen.getByRole("checkbox"), screen.getByRole("button", { name: "Show more folders" })]) {
      expect(element.closest(".print\\:hidden"), element.outerHTML.slice(0, 80)).not.toBeNull();
    }
    cleanup();
    await openResults({ job: { status: "Partial" }, results: { matched: false, failures: [tooLarge(1)], counts: { total: 10, migrated: 9, skipped: 0, failed: 1 } } });
    expect(screen.getByRole("button", { name: "See which one" }).closest(".print\\:hidden")).not.toBeNull();
    cleanup();
    await openResults({ job: { status: "Partial" }, results: { matched: null } });
    expect(screen.getByRole("link", { name: "See what to do next" }).closest(".print\\:hidden")).not.toBeNull();
    for (const element of [box(), section("Messages"), section("Folders"), screen.getByRole("heading", { name: "Message log" })]) expect(element.closest(".print\\:hidden")).toBeNull();
  });

  const DELETED = "The records of this migration were deleted on 27 March 2027.";
  const OPEN = "Delete the stored records…";
  const SECTION = "Delete the stored records";
  const opener = () => screen.queryByRole("button", { name: OPEN });
  const warning = () => screen.getByRole("group", { name: SECTION }).textContent!.startsWith("This page cannot confirm that all mail was copied.");
  const gone = (save: (change: Partial<Migration>) => Response) => {
    save({ dataDeletedAt: "2027-03-27T12:00:00Z" });
    return new Response(null, { status: 204 });
  };
  const deleteNow = async () => {
    await userEvent.click(opener()!);
    await userEvent.click(screen.getByRole("button", { name: "Delete for good" }));
  };

  it.each<[string, string, RegExp]>([
    ["only a person can go on", "GRAPH_MESSAGE_TOO_LARGE", /See which one.*Why messages failed/s],
    ["a second pass is recommended", "GRAPH_REQUEST_REFUSED", /again in step 6/],
  ])("g57_delete_now_asks_once_then_deletes: the page after it points to nothing that is gone, %s", async (_, code, pointers) => {
    let isGone = false;
    const counts = { total: 10, migrated: 9, skipped: 0, failed: 1 };
    const { sent } = await openResults({ job: { status: "Partial" } }, {
      "GET /results": () => json(200, someResults(isGone ? { matched: null, folders: [], failures: [], checkedAt: null, logDeletesAt: null, counts }
        : { matched: false, logDeletesAt: LAST, failures: [tooLarge(1, code)], counts })),
      "DELETE /data": (save) => { isGone = true; return gone(save); },
    });
    // The report first, which has to be saved, then the deletion, before the log, which can be long.
    const follows = (before: Element, after: Element) => Boolean(before.compareDocumentPosition(after) & Node.DOCUMENT_POSITION_FOLLOWING);
    expect(follows(screen.getByRole("heading", { name: "Download the report" }), opener()!)).toBe(true);
    expect(follows(opener()!, screen.getByRole("heading", { name: "Message log" }))).toBe(true);
    expect(isFilled(opener()!)).toBe(false);
    expect(page()).toMatch(pointers);
    await userEvent.click(opener()!);
    expect(sent()).toEqual([]);
    await userEvent.click(screen.getByRole("button", { name: "Delete for good" }));
    await waitFor(() => expect(says(DELETED)).toBe(true));
    await screen.findAllByRole("term");
    expect(sent()).toEqual([["DELETE /data", undefined]]);
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
    expect(screen.getAllByRole("status")[0]).toHaveTextContent(DELETED);
    expect(screen.queryByRole("button", { name: /Delete |Run a second pass|See which/ })).not.toBeInTheDocument();
    for (const name of [SECTION, "Message log", "Download the report", "Why messages failed", "How to switch to the new mailbox"]) {
      expect(screen.queryByRole("heading", { name })).not.toBeInTheDocument();
    }
    expect(page()).not.toMatch(/See which|step \d|Why messages failed|How to switch|under Message log|Download the report|Here you can delete/);
    for (const link of document.querySelectorAll("main a[href^='#']")) {
      expect(document.getElementById(link.getAttribute("href")!.slice(1))).not.toBeNull();
    }
  });

  it.each<[string, () => Promise<Response>]>([
    ["fails", () => Promise.resolve(refusal(500, "INTERNAL", "Something went wrong."))],
    ["is slow", () => new Promise<Response>(() => {})],
  ])("says that the records are gone, also when the read of the job after the deletion %s", async (_, answer) => {
    let isGone = false;
    await openResults({}, { "GET ": () => (isGone ? answer() : json(200, aMigration(ended))), "DELETE /data": (save) => { isGone = true; return gone(save); } });
    await deleteNow();
    await waitFor(() => expect(page()).toContain("The records of this migration were deleted on "));
    expect(screen.getAllByRole("status")[0]).toHaveTextContent("The records of this migration were deleted on ");
    expect(screen.queryByRole("button", { name: /Delete |Run a second pass/ })).not.toBeInTheDocument();
    for (const name of [SECTION, "Message log", "Download the report"]) expect(screen.queryByRole("heading", { name })).not.toBeInTheDocument();
    expect(page()).not.toContain(TRUE);
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
  });

  it("says no day when the records were gone before, until the job is read", async () => {
    let isGone = false;
    await openResults({}, {
      "GET ": () => (isGone ? new Promise<Response>(() => {}) : json(200, aMigration(ended))),
      "DELETE /data": () => { isGone = true; return refusal(409, "DATA_DELETED", "The records of this migration were deleted."); },
    });
    await deleteNow();
    await waitFor(() => expect(page()).toContain("The records of this migration were deleted."));
    expect(screen.getAllByRole("status")[0]).toHaveTextContent("The records of this migration were deleted.");
    expect(page()).not.toMatch(/deleted on|Invalid Date/);
  });

  const none = { total: 0, migrated: 0, skipped: 0, failed: 0 };
  const noFolder = { matched: null, folders: [], counts: none };
  it.each<[string, Parameters<typeof openResults>[0], boolean, boolean]>([
    ["all copied", {}, false, true],
    ["only a person can go on", { job: { status: "Partial" }, results: { matched: false, failures: [tooLarge(1)], counts: { total: 10, migrated: 9, skipped: 0, failed: 1 } } }, true, true],
    ["two old mailboxes in one new one", { job: batch, boxes: [done, { ...other, dest: done.dest }] }, true, true],
    ["not compared", { job: { status: "Partial" }, results: { matched: null } }, true, true],
    ["the run stopped", { job: { status: "Failed" }, boxes: [{ ...done, status: "Failed" }], results: noFolder }, true, true],
    ["no folder was covered", { results: noFolder }, false, false],
    ["no folder was covered, and the source changed", { boxes: [{ ...done, error: changed }], results: noFolder }, true, false],
  ])("g85_panel_says_what_stays: it warns by the rule of the page, %s", async (_, options, warns, hasReport) => {
    await openResults(options);
    await userEvent.click(await screen.findByRole("button", { name: OPEN }));
    expect(warning()).toBe(warns);
    expect(within(screen.getByRole("group", { name: SECTION })).queryAllByRole("link", { name: /^Report/ })).toHaveLength(hasReport ? 2 : 0);
  });

  const large = { matched: false, counts: { total: 10, migrated: 9, skipped: 0, failed: 1 }, failures: [tooLarge(1)] };
  const PASS = "choose Run a second pass first.";
  const COPY = "To copy what is missing";
  const LIST = "To keep the list of failed messages, tick Only failed messages under Message log";
  it.each<[string, Parameters<typeof openResults>[0], string[], string[]]>([
    ["only a person can go on", { job: { status: "Partial" }, results: large }, [PASS, LIST], [COPY]],
    ["not compared", { job: { status: "Partial" }, results: { matched: null } }, [PASS, COPY], [LIST]],
    ["a message to compare", { job: { status: "Partial" }, results: { ...large, failures: [tooLarge(1, "SAME_MESSAGE_ID")] } }, ["tick Only failed messages and messages to compare under"], []],
    ["a check and repair", { job: { mode: "reconcile" } }, [], ["since this run, choose"]], // its button is "Run again"
    ["no folder was covered", { results: { matched: null, folders: [], counts: { total: 0, migrated: 0, skipped: 0, failed: 0 } } }, [], [PASS]],
  ])("hands the panel the facts of the page: %s", async (_, options, has, hasNot) => {
    await openResults(options);
    await userEvent.click(await screen.findByRole("button", { name: OPEN }));
    const panel = screen.getByRole("group", { name: SECTION });
    for (const text of has) expect(panel).toHaveTextContent(text);
    for (const text of hasNot) expect(panel).not.toHaveTextContent(text);
  });

  it("hands the panel the day when the log goes", async () => {
    await openResults({ results: { logDeletesAt: LAST } });
    await screen.findByRole("button", { name: OPEN });
    expect(shownOnPage("The message log and the folder numbers are kept until 27 March 2099.")).toBe(1);
  });

  it("reads the job once when the panel opens", async () => {
    const { asked } = await openResults();
    await screen.findAllByRole("term");
    const before = asked("GET ");
    await userEvent.click(opener()!);
    await waitFor(() => expect(asked("GET ")).toBe(before + 1));
  });

  it("offers no deletion while a run goes on, or before the results are read", async () => {
    await openResults({ job: { status: "Running", finishedAt: null } });
    expect(opener()).not.toBeInTheDocument();
    for (const answer of [() => new Promise<Response>(() => {}), () => refusal(500, "INTERNAL", "Something went wrong.")]) {
      cleanup();
      await openResults({}, { "GET /results": answer });
      expect(opener()).not.toBeInTheDocument();
    }
  });

  it("keeps the deletion out of reach while the result is in doubt", async () => {
    let reads = 0;
    const { snapshot } = await openResults({}, { "GET ": () => (++reads > 2 ? new Promise<Response>(() => {}) : json(200, aMigration(ended))) });
    await screen.findAllByRole("term");
    expect(opener()!.closest("[inert]")).toBeNull();
    snapshot("Completed");
    expect(document.querySelector("[inert] button, [inert] h3")).not.toBeNull();
    expect(screen.queryByRole("button", { name: OPEN })?.closest("[inert]")).not.toBeNull();
  });

  it("g57_delete_now_asks_once_then_deletes: also a migration that was cancelled before its first run", async () => {
    const { asked, sent } = await openResults({ job: { status: "Cancelled", startedAt: null, finishedAt: null } }, { "DELETE /data": gone });
    expect(says("Here you can delete any folder names, passwords and keys that are stored for this migration. No mail is deleted.")).toBe(true);
    expect(page()).not.toContain("Deleted:"); // nothing is, before the click
    await userEvent.click(opener()!);
    const panel = screen.getByRole("group", { name: SECTION });
    expect(within(panel).queryByRole("link")).not.toBeInTheDocument();
    expect(warning()).toBe(false);
    await userEvent.click(screen.getByRole("button", { name: "Delete for good" }));
    await waitFor(() => expect(says(DELETED)).toBe(true));
    expect(sent()).toEqual([["DELETE /data", undefined]]);
    expect(opener()).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
    expect(screen.getAllByRole("status")[0]).toHaveTextContent(DELETED);
    expect(says("Deleted: any folder names, any choice of folders, and any stored passwords and keys. No mail was deleted. Any backups of the database keep the old records until you delete those backups.")).toBe(true);
    expect(asked("GET /results") + asked("GET /audit")).toBe(0);
  });

  const shownOnPage = (start: string) => screen.queryAllByText((_, element) => element!.tagName === "P" && element!.textContent!.startsWith(start)).length;

  it("shows the deletion on the page itself, not only to a screen reader", async () => {
    let isGone = false;
    await openResults({}, { "GET ": () => (isGone ? new Promise<Response>(() => {}) : json(200, aMigration(ended))), "DELETE /data": (save) => { isGone = true; return gone(save); } });
    await deleteNow();
    await waitFor(() => expect(shownOnPage("The records of this migration were deleted on ")).toBe(1));
  });

  it("says that the records are gone when the answer of the deletion is lost", async () => {
    await openResults({}, { "DELETE /data": (save) => { gone(save); throw new TypeError("network"); } });
    await deleteNow();
    await waitFor(() => expect(shownOnPage(DELETED)).toBeGreaterThan(0));
    expect(screen.queryByRole("button", { name: "Run a second pass" })).not.toBeInTheDocument();
  });

  it("says that the records are gone also when a new end of a run takes the panel away first", async () => {
    let job: Partial<Migration> = ended;
    let holds = false;
    let late!: () => void;
    let answer!: () => void;
    await openResults({}, {
      "GET ": () => (holds ? new Promise<Response>((resolve) => { late = () => resolve(json(200, aMigration(job))); }) : json(200, aMigration(job))),
      "DELETE /data": () => new Promise<Response>((resolve) => {
        answer = () => {
          job = { ...job, dataDeletedAt: "2027-03-27T12:00:00Z" };
          resolve(new Response(null, { status: 204 }));
        };
      }),
    });
    await screen.findAllByRole("term");
    holds = true;
    await deleteNow();
    holds = false;
    job = { ...job, finishedAt: "2027-01-05T09:00:00Z" };
    await act(async () => late());
    await act(async () => answer());
    await waitFor(() => expect(shownOnPage(DELETED)).toBeGreaterThan(0));
    expect(opener()).not.toBeInTheDocument();
  });
});
