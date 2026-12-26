import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { MailboxProgress } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aPlan, batchProviders, openStep, ready } from "../test/wizard";

const plain = {
  isBatch: false, pairs: [], includeFolders: [], excludeFolders: [], since: null, before: null, storeSubjects: false,
  keepSecretsUntil: null,
};
const batch = () => json(200, batchProviders);
const next = () => screen.getByRole("button", { name: "Continue" });
const csv = (name = "pairs.csv") => new File(["a@old.com,a@new.com\n"], name, { type: "text/csv" });
const mailbox = (user: string) => ({ source: `${user}@old.com`, dest: `${user}@new.com` }) as MailboxProgress;

describe("StepScope", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("g21_folder_lists_are_sent_and_shown_again", async () => {
    const lists = { excludeFolders: [["Archive"], ["Projects", "2019"]] };
    const page = await openStep("scope", ready, { "PUT /scope": (save) => save(lists) });
    for (const label of ["Include folders", "Exclude folders"]) {
      expect(screen.getByLabelText(label)).toHaveAccessibleDescription(/A folder also stands for all folders below it\./);
    }
    await userEvent.type(screen.getByLabelText("Exclude folders"), "Archive{Enter}{Enter}  {Enter}Projects/2019{Enter}");
    await userEvent.click(next());
    expect(page.sent()[0]).toEqual(["PUT /scope", { ...plain, ...lists }]);
    page.unmount();

    const again = await openStep("scope", { ...ready, ...lists });
    expect(screen.getByLabelText("Exclude folders")).toHaveValue("Archive\nProjects/2019");
    again.unmount();

    const repair = await openStep("scope", { ...ready, mode: "reconcile" });
    expect(screen.getByText(/Copying begins at once/)).toHaveTextContent(
      "Copying begins at once, without a scan and without a review. "
      + "If the destination does not take the name of a folder, the name is changed.",
    );
    repair.unmount();

    const nothing = aPlan({ estimate: { ...aPlan().estimate, folderCount: 0 } });
    await openStep("review", { ...ready, status: "AwaitingApproval" }, { "GET /preflight": () => json(200, nothing) });
    expect(await screen.findByText("No folder is left to copy. Check the folder lists.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start migration" })).toBeDisabled();
  });

  it("sends the dates and the choice about subjects, and shows them again", async () => {
    const page = await openStep("scope", { ...ready, keepSecretsUntil: "2020-01-01T00:00:00Z" }, { "PUT /scope": (save) => save({}) });
    const subjects = "Store message subjects in the log (off by default)";
    expect(screen.getByLabelText(subjects)).not.toBeChecked();
    await userEvent.type(screen.getByLabelText("Only mail since"), "2024-01-01");
    await userEvent.type(screen.getByLabelText("Only mail before"), "2026-07-01");
    await userEvent.click(screen.getByLabelText(subjects));
    await userEvent.click(next());
    const sent = { since: "2024-01-01T00:00:00Z", before: "2026-07-01T00:00:00Z", storeSubjects: true };
    expect(page.sent()[0]).toEqual(["PUT /scope", { ...plain, ...sent }]);
    await waitFor(() => expect(page.step()).toBe("review"));
    page.unmount();

    // A time that did not come from this page stays as it is.
    const other = { ...sent, since: "2024-01-01T08:30:00Z", keepSecretsUntil: "2999-01-01T00:00:00Z" };
    const again = await openStep("scope", { ...ready, ...other }, { "PUT /scope": (save) => save({}) });
    expect(screen.getByLabelText("Only mail since")).toHaveValue("2024-01-01");
    expect(screen.getByLabelText("Only mail before")).toHaveValue("2026-07-01");
    expect(screen.getByLabelText(subjects)).toBeChecked();
    await userEvent.click(next());
    expect(again.sent()[0]).toEqual(["PUT /scope", { ...plain, ...other }]);
  });

  it("offers no batch when a side cannot do it, and says why", async () => {
    await openStep("scope", ready);
    expect(screen.getByRole("radio", { name: /^One mailbox/ })).toBeChecked();
    expect(screen.getByRole("radio", { name: /^Many mailboxes/ })).toBeDisabled();
    expect(screen.getByText(/Make one migration for each mailbox/)).toBeInTheDocument();
    expect(screen.getByText("Copies alice@example.com to alice@example.org.")).toBeInTheDocument();
  });

  it("api_new_21_single_sends_no_pairs", async () => {
    const page = await openStep("scope", ready, { "GET /providers": batch, "PUT /scope": (save) => save({}) });
    await userEvent.click(screen.getByRole("radio", { name: /^Many mailboxes/ }));
    expect(next()).toBeDisabled();
    await userEvent.type(screen.getByLabelText("Source mailbox"), "a@old.com");
    // Typed, but not in the list: it would be lost without a word.
    expect(next()).toBeDisabled();
    await userEvent.type(screen.getByLabelText("Destination mailbox"), "a@new.com{Enter}");
    expect(within(screen.getByRole("table")).getByText("a@old.com")).toBeInTheDocument();
    expect(next()).toBeEnabled();
    await userEvent.click(screen.getByRole("radio", { name: /^One mailbox/ }));
    await userEvent.click(next());
    expect(page.sent()).toEqual([["PUT /scope", plain]]);
  });

  it("api_new_21_wrong_csv_rows_block_the_step", async () => {
    const pairs = ["Row 3: the source mailbox a@old.com is there twice."];
    const page = await openStep("scope", { ...ready, excludeFolders: [["Archive"]] }, {
      "GET /providers": batch,
      "PUT /scope": () => refusal(400, "INVALID_CSV", "The file has mistakes. Correct it, then choose it again.", { pairs }),
    });
    await userEvent.click(screen.getByRole("radio", { name: /^Many mailboxes/ }));
    const file = csv();
    await userEvent.upload(screen.getByLabelText("CSV file"), file);
    await userEvent.click(next());
    expect(await screen.findByRole("alert")).toHaveTextContent(pairs[0]);
    expect(page.step()).toBe("scope");
    expect(page.sent()).toHaveLength(1);
    const [call, body] = page.sent()[0] as readonly [string, FormData];
    expect(call).toBe("PUT /scope");
    expect([...body.keys()]).toEqual(["file", "scope"]);
    expect(body.get("file")).toMatchObject({ name: "pairs.csv", size: file.size });
    expect(JSON.parse(body.get("scope") as string)).toEqual({ ...plain, isBatch: true, excludeFolders: [["Archive"]] });

    // The file was corrected and has its old name. A browser reports only a change of the field.
    expect(screen.getByLabelText<HTMLInputElement>("CSV file").files).toHaveLength(1);
    await userEvent.click(screen.getByLabelText("CSV file"));
    expect(screen.getByLabelText<HTMLInputElement>("CSV file").files).toHaveLength(0);
    expect(next()).toBeDisabled();
  });

  it("shows the pairs that the server read from the file before it goes on", async () => {
    const page = await openStep("scope", { ...ready, mode: "reconcile" }, {
      "GET /providers": batch,
      "PUT /scope": (save) => save({ isBatch: true, mailboxCount: 2 }),
      "GET /mailboxes": () => json(200, [mailbox("a"), mailbox("b")]),
      "POST /reconcile": (save) => save({ status: "Running" }),
    });
    fakeEventSource();
    await userEvent.click(screen.getByRole("radio", { name: /^Many mailboxes/ }));
    await userEvent.type(screen.getByLabelText("Source mailbox"), "typed@old.com");
    await userEvent.type(screen.getByLabelText("Destination mailbox"), "typed@new.com{Enter}");
    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    await userEvent.click(next());
    expect(await screen.findByText("b@old.com")).toBeInTheDocument();
    expect(screen.getByText("The file has 2 pairs. Check them below, then go on.")).toHaveFocus();
    expect(page.step()).toBe("scope");
    expect(page.sent()).toHaveLength(1);
    expect(JSON.parse((page.sent()[0][1] as FormData).get("scope") as string)).toMatchObject({ isBatch: true, pairs: [] });
    await userEvent.click(screen.getByRole("button", { name: "Remove a@old.com" }));
    await userEvent.click(screen.getByRole("button", { name: "Start check and repair" }));
    expect(page.sent().slice(1)).toEqual([
      ["PUT /scope", { ...plain, isBatch: true, pairs: [{ sourceMailbox: "b@old.com", destMailbox: "b@new.com" }] }],
      ["POST /reconcile", undefined],
    ]);
    await waitFor(() => expect(page.step()).toBe("run"));
  });

  it("never sends an empty list because the saved one could not be read", async () => {
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await openStep("scope", { ...ready, isBatch: true }, { "GET /providers": batch, "GET /mailboxes": () => answer() });
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(next()).toBeDisabled();
    answer = () => json(200, [mailbox("a")]);
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("a@old.com")).toBeInTheDocument();
    expect(next()).toBeEnabled();
  });

  it("says why a repair did not start, with the way on", async () => {
    const page = await openStep("scope", { ...ready, mode: "reconcile" }, {
      "PUT /scope": (save) => save({}),
      "POST /reconcile": () => refusal(409, "CONNECTION_NOT_TESTED", "A connection must be tested again, or its password typed again."),
    });
    await userEvent.click(screen.getByRole("button", { name: "Start check and repair" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("A connection must be tested again, or its password typed again.");
    expect(screen.getByRole("link", { name: "Connect the source" })).toHaveAttribute("href", expect.stringMatching(/\/connect\/from$/));
    expect(page.step()).toBe("scope");
  });
});
