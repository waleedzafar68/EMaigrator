import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { fakeServer, refusal } from "../test/app";
import { aFolder, aMailbox, aMigration, someResults } from "../test/fixtures";
import { m365, ready, workmail } from "../test/wizard";
import { DeleteData } from "./DeleteData";

const gone = { hasSecret: false };
/** A job that has ended, with nothing but the records that every job has. */
const job = aMigration({ ...ready, status: "Completed", connections: { from: { ...workmail, ...gone }, to: { ...m365, ...gone } } });

function open(change: Partial<Parameters<typeof DeleteData>[0]> = {}, answers: Parameters<typeof fakeServer>[0] = {}) {
  const calls = fakeServer(answers);
  const onDeleted = vi.fn();
  const view = render(<DeleteData job={job} results={someResults()} mailboxes={[]} onDeleted={onDeleted} {...change} />);
  return { calls, onDeleted, ...view };
}

const press = (name: string) => userEvent.click(screen.getByRole("button", { name }));
const panel = () => screen.queryByRole("group", { name: "Delete the records" });
const shown = async (change?: Parameters<typeof open>[0]) => {
  const view = open(change);
  await press("Delete the records now");
  const text = panel()!.textContent;
  view.unmount();
  return text;
};

const CALL = `DELETE /migrations/${job.id}/data`;
const STILL_OPEN = "Messages are still open in this migration. After the deletion this page can no longer say which ones.";

describe("DeleteData", () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it("g57_delete_now_asks_once_then_deletes", async () => {
    const { calls, onDeleted } = open({}, { [CALL]: () => new Response(null, { status: 204 }) });
    const opener = screen.getByRole("button", { name: "Delete the records now" });
    expect(panel()).not.toBeInTheDocument();
    await userEvent.click(opener);
    expect(panel()).toHaveFocus();
    expect(opener).toHaveAttribute("aria-expanded", "true");
    await press("Cancel");
    expect(panel()).not.toBeInTheDocument();
    expect(opener).toHaveFocus();
    await userEvent.click(opener);
    await userEvent.keyboard("{Escape}");
    expect(panel()).not.toBeInTheDocument();
    expect(calls).toEqual([]);
    await userEvent.click(opener);
    await press("Delete the records");
    await waitFor(() => expect(onDeleted).toHaveBeenCalledOnce());
    expect(calls).toEqual([[CALL, undefined]]);
  });

  it("g57_delete_now_asks_once_then_deletes: one request while the server works", async () => {
    const { calls, onDeleted } = open(); // the server never answers
    await press("Delete the records now");
    await press("Delete the records");
    await press("Deleting…");
    await press("Cancel");
    await userEvent.keyboard("{Escape}");
    expect(panel()).toBeInTheDocument();
    expect(calls).toHaveLength(1);
    expect(onDeleted).not.toHaveBeenCalled();
  });

  it("g57_delete_now_asks_once_then_deletes: an error stays in the panel", async () => {
    const { onDeleted } = open({}, { [CALL]: () => refusal(409, "INVALID_STATE", "This is not possible at this point of the migration.") });
    await press("Delete the records now");
    await press("Delete the records");
    const alert = await screen.findByRole("alert");
    expect(panel()).toContainElement(alert);
    expect(alert).toHaveTextContent("This is not possible at this point of the migration.");
    await press("Cancel");
    await press("Delete the records now");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(onDeleted).not.toHaveBeenCalled();
  });

  it("g57_delete_now_asks_once_then_deletes: the records are gone already", async () => {
    const { onDeleted } = open({}, { [CALL]: () => refusal(409, "DATA_DELETED", "The data of this migration was deleted.") });
    await press("Delete the records now");
    await press("Delete the records");
    await waitFor(() => expect(onDeleted).toHaveBeenCalledOnce());
  });

  it("g85_panel_says_what_stays", async () => {
    open();
    await press("Delete the records now");
    expect(panel()).toHaveTextContent(
      "This deletes the folder names and the message ids of this migration from the EMaigrator database. It does not touch any mail. "
      + "The two mailbox addresses, the counts and the other settings stay, so that this page still works. "
      + "Backups of the database keep the old records until you delete them. This migration cannot run again afterwards.",
    );
    expect(panel()).toHaveTextContent("The report cannot be made after the deletion.");
    const report = `/api/v1/migrations/${job.id}/report?format=`;
    expect(screen.getByRole("link", { name: "Report to print (PDF)" })).toHaveAttribute("href", `${report}pdf`);
    expect(screen.getByRole("link", { name: "Report as a table (CSV)" })).toHaveAttribute("href", `${report}csv`);
  });

  it("g85_panel_says_what_stays: it names only what the migration has", async () => {
    const all = "the folder names, the folder filter, the message ids, the subjects and the stored passwords of";
    const full = { ...job, storeSubjects: true, excludeFolders: [["Junk"]], connections: { from: workmail, to: m365 } };
    expect(await shown({ job: full })).toContain(all);
    expect(await shown({ job: { ...job, includeFolders: [["INBOX"]] } })).toContain("the folder names, the folder filter and the message ids of");
    // A password of one mailbox of a batch.
    const batch = await shown({ job: { ...job, isBatch: true }, mailboxes: [aMailbox(), aMailbox({ id: "b2", hasSecret: true })] });
    expect(batch).toContain("the folder names, the message ids and the stored passwords of");
    expect(batch).toContain("The mailbox addresses, the counts");
    expect(batch).not.toContain("two");
  });

  it("g85_panel_says_what_stays: it warns when something is open", async () => {
    const counts = { total: 10, migrated: 9, skipped: 0, failed: 1 };
    for (const results of [
      someResults({ matched: false, counts }),
      someResults({ matched: false, folders: [aFolder({ destMissing: 1 })] }),
      someResults({ matched: null, folders: [aFolder({ sourceCount: null })] }),
      // Failed, and the folders are not listed.
      someResults({ matched: null, counts, folders: [] }),
    ]) {
      const text = await shown({ results });
      expect(text).toMatch(new RegExp(`^${STILL_OPEN}`));
    }
    expect(await shown({ results: someResults() })).not.toContain(STILL_OPEN);
    // No folder was in the scope: there is nothing to name.
    expect(await shown({ results: someResults({ matched: null, folders: [], counts: { total: 0, migrated: 0, skipped: 0, failed: 0 } }) })).not.toContain(STILL_OPEN);
  });

  it("g85_panel_says_what_stays: a migration that never ran has no report", async () => {
    open({ results: null });
    await press("Delete the records now");
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
    expect(panel()).not.toHaveTextContent("report");
  });
});
