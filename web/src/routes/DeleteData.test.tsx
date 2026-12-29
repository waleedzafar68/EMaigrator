import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { fakeServer, refusal } from "../test/app";
import { aMigration } from "../test/fixtures";
import { ready } from "../test/wizard";
import { DeleteData } from "./DeleteData";

/** A job that has ended, with nothing but the records that every job has. */
const job = aMigration({ ...ready, status: "Completed" });

function open(change: Partial<Parameters<typeof DeleteData>[0]> = {}, answers: Parameters<typeof fakeServer>[0] = {}) {
  const calls = fakeServer(answers);
  const onDeleted = vi.fn();
  const onAsk = vi.fn();
  const view = render(
    <DeleteData job={job} hasLog keptUntil="2099-03-27T12:00:00Z" warning={null} needsPass={false} failedBox={null} onAsk={onAsk} onDeleted={onDeleted} {...change} />,
  );
  return { calls, onDeleted, onAsk, ...view };
}

const press = (name: string) => userEvent.click(screen.getByRole("button", { name }));
const OPEN = "Delete the stored records…";
const RED = "Delete for good";
const KEEP = "Keep the records";
const panel = () => screen.queryByRole("group", { name: "Delete the stored records" });
const opener = () => screen.queryByRole("button", { name: OPEN });
/** The paragraphs and list items of the panel, in their order. */
const lines = () => [...panel()!.querySelectorAll("p, li")].map((line) => line.textContent!.trim());
const shown = async (change?: Parameters<typeof open>[0]) => {
  const view = open(change);
  await press(OPEN);
  const text = lines();
  view.unmount();
  return text;
};

const CALL = `DELETE /migrations/${job.id}/data`;
const WARNS = "This page cannot confirm that all mail was copied. Keep the old mailbox for now.";
const NAMES = "After the deletion, this page can no longer show which messages and folders you still have to look at.";
const COPY = " To copy what is missing, you would then have to start a new migration.";
const FINAL = "This cannot be undone. This migration cannot run again afterwards.";
const PASS = "If new mail has arrived in the old mailbox since this run, choose Run a second pass first.";
const REPORT = "Save the report first. It cannot be made after the deletion, and it does not list single messages.";
const LOG = "the whole message log";
const PRINT = "To keep a list of messages, print this page. Empty the search first, and press Load more under Message log until you see all that you need.";

describe("DeleteData", () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it("g57_delete_now_asks_once_then_deletes", async () => {
    const { calls, onDeleted, onAsk } = open({}, { [CALL]: () => new Response(null, { status: 204 }) });
    expect(panel()).not.toBeInTheDocument();
    await press(OPEN);
    expect(panel()).toHaveFocus();
    expect(opener()).not.toBeInTheDocument(); // one button to delete, not two
    expect(onAsk).toHaveBeenCalledOnce(); // the job can have changed since the page read it
    await press(KEEP);
    expect(panel()).not.toBeInTheDocument();
    expect(opener()).toHaveFocus();
    await press(OPEN);
    await userEvent.keyboard("{Escape}");
    expect(panel()).not.toBeInTheDocument();
    expect(opener()).toHaveFocus();
    expect(calls).toEqual([]);
    await press(OPEN);
    await press(RED);
    await waitFor(() => expect(onDeleted).toHaveBeenCalledExactlyOnceWith(true));
    expect(calls).toEqual([[CALL, undefined]]);
  });

  it("g57_delete_now_asks_once_then_deletes: neither a double click nor a held Enter does a second thing", async () => {
    const { calls } = open();
    await userEvent.dblClick(opener()!);
    expect(panel()).toBeInTheDocument();
    // The second click of the double click, on whatever took the place of the button.
    for (const link of screen.getAllByRole("link")) expect(fireEvent.click(link, { detail: 2 })).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: RED }), { detail: 2 });
    expect(calls).toEqual([]);
    cleanup();
    const held = open();
    opener()!.focus();
    await userEvent.keyboard("{Enter}");
    screen.getByRole("button", { name: KEEP }).focus();
    await userEvent.keyboard("{Enter>8/}");
    expect(panel()).not.toBeInTheDocument();
    expect(held.calls).toEqual([]);
  });

  it("g57_delete_now_asks_once_then_deletes: one request while the server works", async () => {
    const { calls, onDeleted } = open(); // the server never answers
    await press(OPEN);
    await press(RED);
    await press("Deleting…");
    await press(KEEP);
    await userEvent.keyboard("{Escape}");
    expect(panel()).toBeInTheDocument();
    expect(calls).toHaveLength(1);
    expect(onDeleted).not.toHaveBeenCalled();
  });

  it("g57_delete_now_asks_once_then_deletes: an error stays in the panel, and a refusal reads the job", async () => {
    const { onDeleted, onAsk } = open({}, { [CALL]: () => refusal(409, "INVALID_STATE", "This is not possible at this point of the migration.") });
    await press(OPEN);
    onAsk.mockClear();
    await press(RED);
    const alert = await screen.findByRole("alert");
    expect(panel()).toContainElement(alert);
    expect(alert).toHaveTextContent("This is not possible at this point of the migration.");
    expect(onAsk).toHaveBeenCalledOnce();
    await press(KEEP);
    await press(OPEN);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(onDeleted).not.toHaveBeenCalled();
  });

  it("g57_delete_now_asks_once_then_deletes: the keyboard deletes too", async () => {
    const { calls } = open();
    await press(OPEN);
    screen.getByRole("button", { name: RED }).focus();
    await userEvent.keyboard("{Enter}");
    expect(calls).toEqual([[CALL, undefined]]);
  });

  it.each([
    ["the server cannot be reached", () => { throw new TypeError("network"); }],
    ["the server failed", () => refusal(500, "INTERNAL", "Something went wrong.")],
    ["the sign-in has ended", () => refusal(401, "UNAUTHENTICATED", "Sign in first.")],
  ])("g57_delete_now_asks_once_then_deletes: a failure is not a deletion, and reads the job: %s", async (_, answer) => {
    const { onDeleted, onAsk } = open({}, { [CALL]: answer });
    await press(OPEN);
    onAsk.mockClear();
    await press(RED);
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(onAsk).toHaveBeenCalledOnce(); // the answer can be lost after the deletion
    expect(onDeleted).not.toHaveBeenCalled();
  });

  it("g57_delete_now_asks_once_then_deletes: the records are gone already", async () => {
    const { onDeleted } = open({}, { [CALL]: () => refusal(409, "DATA_DELETED", "The records of this migration were deleted.") });
    await press(OPEN);
    await press(RED);
    await waitFor(() => expect(onDeleted).toHaveBeenCalledExactlyOnceWith(false)); // not today
  });

  it("g85_panel_says_what_stays", async () => {
    expect(await shown()).toEqual([
      FINAL,
      REPORT,
      "This is deleted:", LOG, "the folder names and the folder numbers", "any stored passwords and keys of this migration",
      "This stays:", "the two mailbox addresses, the totals of each mailbox and the other settings",
      "the old records in any backups of the EMaigrator database, until you delete those backups",
    ]);
    open();
    await press(OPEN);
    const report = `/api/v1/migrations/${job.id}/report?format=`;
    for (const [name, format] of [["Report to print (PDF)", "pdf"], ["Report as a table (CSV)", "csv"]]) {
      const link = screen.getByRole("link", { name });
      expect(link).toHaveAttribute("href", `${report}${format}`);
      expect(link).toHaveAttribute("download");
    }
  });

  it("g85_panel_says_what_stays: it names only what the migration has", async () => {
    const full = await shown({ job: { ...job, storeSubjects: true, excludeFolders: [["Junk"]] } });
    expect(full).toContain(`${LOG}, with the subjects that are still stored`);
    expect(full).toContain("your choice of folders");
    expect(await shown({ job: { ...job, includeFolders: [["INBOX"]] } })).toContain("your choice of folders");
    const batch = await shown({ job: { ...job, isBatch: true } });
    expect(batch).toContain("the mailbox addresses, the totals of each mailbox and the other settings");
    const never = await shown({ job: { ...job, status: "Cancelled", startedAt: null }, hasLog: false });
    expect(never[0]).toBe("This cannot be undone. This migration cannot run afterwards.");
    expect(never).toContain("any folder names");
    expect(never).toContain("the two mailbox addresses and the other settings");
    expect(never.join(" ")).not.toMatch(/message log|folder numbers|report/);
  });

  it("g85_panel_says_what_stays: a run that was cancelled after its start did run", async () => {
    const stopped = await shown({ job: { ...job, status: "Cancelled", startedAt: "2027-01-04T10:00:00Z" } });
    expect(stopped[0]).toBe(FINAL);
    expect(stopped).toContain("the two mailbox addresses, the totals of each mailbox and the other settings");
  });

  it("g85_panel_says_what_stays: it warns when something is open, and says what to save", async () => {
    const texts = await shown({ warning: { isByHand: false } });
    expect(texts.slice(0, 6)).toEqual([WARNS, NAMES + COPY, FINAL, REPORT, PRINT, "This is deleted:"]);
    const byHand = await shown({ warning: { isByHand: true }, job: { ...job, isBatch: true } });
    expect(byHand.slice(0, 2)).toEqual([WARNS.replace("mailbox", "mailboxes"), NAMES]); // a new migration copies nothing of it
    expect(await shown()).not.toContain(WARNS);
  });

  it.each([
    ["with a warning", { isByHand: false }, [WARNS, NAMES + COPY, FINAL]],
    ["without one", null, [FINAL]],
  ])("g85_panel_says_what_stays: the button that deletes has it as its description, %s", async (_, warning, said) => {
    open({ warning });
    await press(OPEN);
    const red = screen.getByRole("button", { name: RED });
    for (const text of said) expect(red).toHaveAccessibleDescription(expect.stringContaining(text));
    if (!warning) expect(red).toHaveAccessibleDescription(FINAL);
  });

  it("g85_panel_says_what_stays: it speaks of a second pass only when one would copy something", async () => {
    expect(await shown({ needsPass: true })).toContain(PASS);
    expect(await shown({ needsPass: true, job: { ...job, isBatch: true } })).toContain(PASS.replace("mailbox", "mailboxes"));
    expect(await shown()).not.toContain(PASS);
    expect(await shown({ needsPass: true, job: { ...job, before: "2020-01-01T00:00:00Z" } })).not.toContain(PASS);
  });

  it("g85_panel_says_what_stays: it says how to keep the list of failed messages, with the name of the box", async () => {
    const list = await shown({ warning: { isByHand: true }, failedBox: "Only failed messages and messages to compare" });
    expect(list).toContain("To keep the list of failed messages, tick Only failed messages and messages to compare under Message log and empty the search. Press Load more until the button is gone, then print this page.");
    expect(list).not.toContain(PRINT);
  });

  it("g85_panel_says_what_stays: without a log it offers no report", async () => {
    open({ hasLog: false, warning: { isByHand: false } });
    await press(OPEN);
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
    expect(panel()).not.toHaveTextContent("report");
  });

  it("asks the page when a report is loaded, as the refusal of a download stays in the browser", async () => {
    const { onAsk } = open();
    await press(OPEN);
    onAsk.mockClear();
    const stop = (event: Event) => event.preventDefault();
    document.addEventListener("click", stop);
    await userEvent.click(screen.getByRole("link", { name: "Report as a table (CSV)" }));
    document.removeEventListener("click", stop);
    expect(onAsk).toHaveBeenCalledOnce();
  });

  it("says above the button what is kept, and until when", async () => {
    const KEPT = "The message log and the folder numbers are kept until 27 March 2099. They are in your own database, readable for anyone who can open it. "
      + "Here you can delete them earlier, with any stored passwords and keys. No mail is deleted.";
    const NO_DAY = "Here you can delete the message log, the folder numbers and any stored passwords and keys of this migration. No mail is deleted.";
    const NO_LOG = "Here you can delete any folder names, passwords and keys that are stored for this migration. No mail is deleted.";
    for (const [change, text] of [[{}, KEPT], [{ keptUntil: null }, NO_DAY], [{ keptUntil: "2020-01-01T00:00:00Z" }, NO_DAY], [{ hasLog: false }, NO_LOG]] as const) {
      const view = open(change);
      expect(screen.getByText(text)).toBeInTheDocument();
      view.unmount();
    }
  });
});
