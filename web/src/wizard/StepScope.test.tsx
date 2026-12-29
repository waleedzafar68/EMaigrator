import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { MailboxProgress, Migration, ScopeRequest } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration } from "../test/fixtures";
import { aPlan, authFailed, m365, openStep, ready, workmail } from "../test/wizard";

const plain = {
  isBatch: false, pairs: [], includeFolders: [], excludeFolders: [], since: null, before: null, storeSubjects: false,
  keepSecretsUntil: null,
};
const sourceConnection = { auth: workmail.auth, settings: workmail.settings };
/** One secret of this source opens every mailbox. */
const impersonation: Partial<Migration> = { ...ready, connections: { from: { ...workmail, auth: "WorkMailImpersonation" }, to: m365 } };
const passwordOf = (user: string) => screen.queryByLabelText(`Password for ${user}@old.com`);
const addPair = async (user: string) => {
  await userEvent.type(screen.getByLabelText("Source mailbox"), `${user}@old.com`);
  await userEvent.type(screen.getByLabelText("Destination mailbox"), `${user}@new.com{Enter}`);
};
const many = () => userEvent.click(screen.getByRole("radio", { name: /^Many mailboxes/ }));
const next = () => screen.getByRole("button", { name: "Continue" });
/** The same button while a file is chosen. */
const read = () => screen.getByRole("button", { name: "Read the file" });
const csv = (name = "pairs.csv") => new File(["a@old.com,a@new.com\n"], name, { type: "text/csv" });
const mailbox = (user: string, more: Partial<MailboxProgress> = {}) =>
  ({ source: `${user}@old.com`, dest: `${user}@new.com`, hasSecret: false, error: null, ...more }) as MailboxProgress;
const sources = () => screen.getAllByRole("button", { name: /^Remove/ }).map((button) => button.getAttribute("aria-label")!.replace("Remove ", ""));

const ofStep3 = "Leave it empty to use the password that you typed in step 3, Source.";
const CHANGED = "The source connection has changed. Type the passwords again.";
/** It can break before its "@", so its text stands in pieces. */
const address = (text: string) => (_: string, element: Element | null) => element?.tagName === "TD" && element.textContent!.replace(/^to /, "") === text;

describe("StepScope", () => {
  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

  it("f4_scope_sends_the_chosen_day", async () => {
    vi.useFakeTimers({ now: new Date("2027-01-01T10:00:00Z"), toFake: ["Date"] });
    const until = () => screen.getByLabelText("Keep the passwords for a second pass until");
    const ways: [string | null, string, string | null, string[], RegExp][] = [
      [null, "2027-01-10", "2027-01-10T23:59:59Z", ["2027-01-02", "2027-01-14"], /deleted on 10 January 2027\.$/],
      [null, "", null, ["2027-01-02", "2027-01-14"], /deleted when the run ends\.$/],
      ["2027-01-10T23:59:59Z", "", null, ["2027-01-02", "2027-01-14"], /deleted when the run ends\.$/],
      ["2027-01-15T08:00:00Z", "2027-01-15", "2027-01-15T08:00:00Z", ["2027-01-02", "2027-01-15"], /deleted on 15 January 2027\.$/], // saved by the command line
      ["2026-12-31T23:59:59Z", "", null, ["2027-01-02", "2027-01-14"], /deleted when the run ends\.$/], // they are gone
    ];
    for (const [saved, day, sent, range, says] of ways) {
      const page = await openStep("scope", { ...ready, keepSecretsUntil: saved }, { "PUT /scope": (save) => save({}) });
      expect(until()).not.toBeRequired();
      expect(until()).toHaveAccessibleDescription("Leave empty to delete them when the run ends. A second pass copies the mail that arrives while you switch to the new mailbox. Days are counted in UTC.");
      expect([until().getAttribute("min"), until().getAttribute("max")], String(saved)).toEqual(range);
      if ((until() as HTMLInputElement).value !== day) fireEvent.change(until(), { target: { value: day } });
      await many();
      expect(screen.getByText(/^Passwords are kept encrypted and/)).toHaveTextContent(says);
      await userEvent.click(screen.getByRole("radio", { name: /^One mailbox/ }));
      await userEvent.click(next());
      expect(page.sent()[0], String(saved)).toEqual(["PUT /scope", { ...plain, keepSecretsUntil: sent }]);
      page.unmount();
    }
  });

  it("g21_folder_lists_are_sent_and_shown_again", async () => {
    const lists = { includeFolders: [["INBOX"]], excludeFolders: [["Archive"], ["Projects", "2019"]] };
    const page = await openStep("scope", ready, { "PUT /scope": (save) => save(lists) });
    expect(screen.getByLabelText("Include folders")).toHaveAccessibleDescription(
      "Optional. Empty means all folders. One folder on each line, with / between the levels, for example Projects/2019. "
      + "A folder also stands for all folders below it. A folder with / in its own name cannot be entered here.",
    );
    expect(screen.getByLabelText("Exclude folders")).toHaveAccessibleDescription("Optional. Written as above. Exclude wins over include.");
    await userEvent.type(screen.getByLabelText("Include folders"), "INBOX");
    await userEvent.type(screen.getByLabelText("Exclude folders"), "Archive{Enter}{Enter}  {Enter}Projects/2019{Enter}");
    await userEvent.click(next());
    expect(page.sent()[0]).toEqual(["PUT /scope", { ...plain, ...lists }]);
    page.unmount();

    const again = await openStep("scope", { ...ready, ...lists });
    expect(screen.getByLabelText("Include folders")).toHaveValue("INBOX");
    expect(screen.getByLabelText("Exclude folders")).toHaveValue("Archive\nProjects/2019");
    again.unmount();

    const repair = await openStep("scope", { ...ready, mode: "reconcile" });
    expect(screen.getByText(/Copying begins at once/)).toHaveTextContent(
      "Copying begins at once, without a scan and without a review. "
      + "If the destination does not take the name of a folder, the name is changed.",
    );
    expect(screen.queryByText(/Check the folder names/)).not.toBeInTheDocument();
    for (const label of ["Include folders", "Exclude folders"]) {
      expect(screen.getByLabelText(label)).toHaveAccessibleDescription(/\. A wrong name is not reported before the start\.$/);
    }
    repair.unmount();

    const nothing = aPlan({ estimate: { ...aPlan().estimate, folderCount: 0 } });
    await openStep("review", { ...ready, status: "AwaitingApproval" }, { "GET /preflight": () => json(200, nothing) });
    expect(await screen.findByText("No folder is left to copy. Check the folder lists.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Start migration" })).toBeDisabled();
  });

  it("says that the folder choice was deleted with the records", async () => {
    await openStep("scope", { ...ready, status: "Completed", dataDeletedAt: "2027-04-04T10:00:00Z" });
    expect(screen.getByLabelText("Include folders")).toHaveAccessibleDescription("Any folder choice was deleted with the records of this migration, so these two fields say nothing.");
    expect(screen.getByLabelText("Exclude folders")).toHaveAccessibleDescription("");
  });

  it("sends saved folder names as they are, and splits only a new line", async () => {
    const includeFolders = [["Offers/2024"], ["Offers", "2024"], ["Archive "], [" Projects", "2019"], ["x", "a//b"]];
    const excludeFolders = [["Offers/2024"], ["Archive "]];
    const page = await openStep("scope", { ...ready, includeFolders, excludeFolders }, { "PUT /scope": (save) => save({}) });
    await userEvent.click(next());
    expect(page.sent()[0]).toEqual(["PUT /scope", { ...plain, includeFolders, excludeFolders }]);
    page.unmount();

    const again = await openStep("scope", { ...ready, includeFolders, excludeFolders }, { "PUT /scope": (save) => save({}) });
    await userEvent.type(screen.getByLabelText("Exclude folders"), "{Enter} Work/2020 ");
    await userEvent.click(next());
    expect(again.sent()[0][1]).toMatchObject({ includeFolders, excludeFolders: [...excludeFolders, ["Work", "2020"]] });
  });

  it("starts a repair only with the button, not with Enter in a field", async () => {
    fakeEventSource();
    const page = await openStep("scope", { ...ready, mode: "reconcile" }, {
      "PUT /scope": (save) => save({}),
      "POST /reconcile": (save) => save({ status: "Running" }),
    });
    for (const control of [
      screen.getByLabelText("Only mail since"), screen.getByLabelText("Only mail before"),
      screen.getByRole("radio", { name: /^One mailbox/ }), screen.getByRole("checkbox"),
    ]) {
      control.focus();
      await userEvent.keyboard("{Enter}");
    }
    expect(page.sent()).toEqual([]);
    await userEvent.click(screen.getByRole("button", { name: "Start check and repair" }));
    expect(page.sent().map(([call]) => call)).toEqual(["PUT /scope", "POST /reconcile"]);
    await waitFor(() => expect(page.step()).toBe("run"));
  });

  it.each<[string, Partial<Migration>]>([
    ["source", { connections: { from: { ...workmail, settings: { ...workmail.settings, accountEmail: "carol@example.com" } }, to: m365 } }],
    ["destination", { connections: { from: workmail, to: { ...m365, settings: { ...m365.settings, accountEmail: "carol@example.org" } } } }],
    ["mode", { mode: "migrate" }],
  ])("does not start a repair that was changed in another window: %s", async (_, change) => {
    const page = await openStep("scope", { ...ready, mode: "reconcile" }, { "PUT /scope": (save) => save(change) });
    await userEvent.click(screen.getByRole("button", { name: "Start check and repair" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("This migration was changed in another window. Check it again, then start.");
    expect(alert).toHaveFocus();
    expect(page.sent().map(([call]) => call)).toEqual(["PUT /scope"]);
    if (change.mode) expect(next()).toBeEnabled();
    else expect(screen.getByText(/^Copies .*carol@/)).toBeInTheDocument();
  });

  it("leads straight to the heading of the run page when a check and repair starts", async () => {
    fakeEventSource();
    const page = await openStep("scope", { ...ready, mode: "reconcile" }, {
      "PUT /scope": (save) => save({}),
      "POST /reconcile": (save) => save({ status: "Running" }),
      "GET /mailboxes": () => json(200, []),
    });
    const focused: string[] = [];
    const note = (event: FocusEvent) => focused.push((event.target as HTMLElement).textContent!);
    document.addEventListener("focusin", note);
    const seen: string[] = [];
    const watch = new MutationObserver(() => seen.push(document.body.textContent!));
    watch.observe(document.body, { childList: true, subtree: true });
    await userEvent.click(screen.getByRole("button", { name: "Start check and repair" }));
    await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Checking and repairing your mail"));
    await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveFocus());
    watch.disconnect();
    document.removeEventListener("focusin", note);
    expect(page.step()).toBe("run");
    expect(focused).toEqual(["Start check and repair", "Checking and repairing your mail"]);
    expect(seen.filter((text) => text.includes("This migration has started"))).toEqual([]);
  });

  it.each(["before", "after"])("locks the step that the person has gone to when the repair starts %s its read", async (order) => {
    const running = aMigration({ ...ready, mode: "reconcile", status: "Running" });
    let finish: (response: Response) => void = () => {};
    let read = () => json(200, { ...running, status: "Draft" }) as Response | Promise<Response>;
    const page = await openStep("scope", { ...ready, mode: "reconcile" }, {
      "GET ": () => read(),
      "PUT /scope": (save) => save({}),
      "POST /reconcile": () => new Promise((resolve) => { finish = resolve; }),
    });
    await userEvent.click(screen.getByRole("button", { name: "Start check and repair" }));
    let answer: (response: Response) => void = () => {};
    if (order === "before") read = () => new Promise((resolve) => { answer = resolve; });
    await userEvent.click(screen.getByRole("link", { name: "Task" }));
    await act(async () => finish(json(200, running)));
    await act(async () => answer(json(200, { ...running, status: "Draft" })));
    expect((await screen.findByText(/^This migration has started/)).closest("p")).toHaveFocus();
    expect(page.step()).toBe("mode");
  });

  it("takes nothing that is typed while it saves, and keeps the focus", async () => {
    let finish = () => {};
    const page = await openStep("scope", ready, {
      "PUT /scope": () => new Promise((resolve) => { finish = () => resolve(refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { before: ["No."] })); }),
    });
    await userEvent.type(screen.getByLabelText("Only mail since"), "2024-01-01");
    await userEvent.keyboard("{Enter}");
    const button = screen.getByRole("button", { name: "Saving…" });
    expect(button).toHaveFocus();
    expect(screen.getByLabelText("Exclude folders")).toBeDisabled();
    await userEvent.click(button);
    expect(page.sent()).toHaveLength(1);
    await act(async () => finish());
    expect(screen.getByLabelText("Exclude folders")).toBeEnabled();
    expect(screen.getByRole("alert")).toHaveTextContent(/^No\.$/); // at its field, not a second time above
    expect(screen.getByLabelText("Only mail before")).toHaveFocus();
  });

  it("speaks of no second pass before a check and repair", async () => {
    await openStep("scope", { ...ready, mode: "reconcile" });
    expect(screen.getByLabelText("Keep the passwords for another run until")).toHaveAccessibleDescription("Leave empty to delete them when the run ends. Days are counted in UTC.");
    expect(document.querySelector("main")).not.toHaveTextContent("second pass");
  });

  it("sends the dates and the choice about subjects, and shows them again", async () => {
    const page = await openStep("scope", { ...ready, keepSecretsUntil: "2020-01-01T00:00:00Z" }, { "PUT /scope": (save) => save({}) });
    const subjects = "Store message subjects in the log";
    expect(screen.getByLabelText(subjects)).not.toBeChecked();
    expect(screen.getByLabelText(subjects)).toHaveAccessibleDescription(
      "Makes a message easier to find in the log. Subjects can contain private information.",
    );
    expect(screen.getByLabelText("Only mail before")).toHaveAccessibleDescription(/This day is not included\./);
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
    again.unmount();

    const cleared = await openStep("scope", { ...ready, ...other }, { "PUT /scope": (save) => save({}) });
    await userEvent.clear(screen.getByLabelText("Only mail since"));
    await userEvent.click(next());
    expect(cleared.sent()[0][1]).toMatchObject({ since: null, before: other.before });
  });

  it("names the two accounts while one mailbox is copied", async () => {
    await openStep("scope", ready);
    expect(screen.getByRole("radio", { name: /^One mailbox/ })).toBeChecked();
    expect(screen.getByText("Copies alice@example.com to alice@example.org.")).toBeInTheDocument();
  });

  it("api_new_21_single_sends_no_pairs", async () => {
    const page = await openStep("scope", ready, { "PUT /scope": (save) => save({}) });
    await userEvent.click(screen.getByRole("radio", { name: /^Many mailboxes/ }));
    expect(next()).toBeDisabled();
    await userEvent.type(screen.getByLabelText("Source mailbox"), " a@old.com");
    // Typed, but not in the list: it would be lost without a word.
    expect(next()).toBeDisabled();
    await userEvent.type(screen.getByLabelText("Destination mailbox"), "a@new.com{Enter}");
    expect(within(screen.getByRole("table")).getByText(address("a@old.com"))).toBeInTheDocument();
    expect(screen.getAllByRole("columnheader").slice(0, 2).map((head) => head.textContent)).toEqual(["Source mailbox", "Destination mailbox"]);
    expect(next()).toBeEnabled();
    await userEvent.click(next());
    expect(page.sent()).toEqual([
      ["PUT /scope", { ...plain, isBatch: true, pairs: [{ sourceMailbox: "a@old.com", destMailbox: "a@new.com" }] }],
    ]);
    page.unmount();

    const single = await openStep("scope", { ...ready, isBatch: true }, {
      "GET /mailboxes": () => json(200, [mailbox("a")]), "PUT /scope": (save) => save({}),
    });
    await userEvent.click(screen.getByRole("radio", { name: /^One mailbox/ }));
    await userEvent.click(next());
    expect(single.sent()).toEqual([["PUT /scope", plain]]);
  });

  it("shows the first 200 pairs and sends all", async () => {
    const all = Array.from({ length: 201 }, (_, n) => mailbox(`u${n}`));
    const page = await openStep("scope", { ...ready, isBatch: true }, {
      "GET /mailboxes": () => json(200, all), "PUT /scope": (save) => save({}),
    });
    expect(await screen.findByText("The first 200 of 201 pairs. All are part of the migration.")).toBeInTheDocument();
    expect(sources()).toHaveLength(200);
    expect(screen.queryByText(address("u200@old.com"))).not.toBeInTheDocument();
    await userEvent.click(next());
    const { pairs } = page.sent()[0][1] as ScopeRequest;
    expect(pairs).toHaveLength(201);
    expect(pairs[200]).toEqual({ sourceMailbox: "u200@old.com", destMailbox: "u200@new.com" });
  });

  it("keeps the optional part closed until it has a value or a mistake", async () => {
    const part = () => screen.getByText("Dates, folders and log (optional)").closest("details")!;
    const page = await openStep("scope", ready, {
      "PUT /scope": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { before: ["Choose a time after “Only mail since”."] }),
    });
    expect(part().open).toBe(false);
    for (const label of ["Only mail since", "Only mail before", "Include folders", "Exclude folders", "Store message subjects in the log"]) {
      expect(part()).toContainElement(screen.getByLabelText(label));
    }
    await userEvent.click(next());
    await waitFor(() => expect(screen.getByLabelText("Only mail before")).toHaveFocus());
    expect(part().open).toBe(true);

    // The browser finds a mistake too, and cannot show it in a closed part.
    part().open = false;
    fireEvent.invalid(screen.getByLabelText("Only mail since"));
    expect(part().open).toBe(true);
    page.unmount();

    for (const saved of [
      { since: "2024-01-01T00:00:00Z" }, { before: "2024-01-01T00:00:00Z" }, { includeFolders: [["A"]] }, { excludeFolders: [["A"]] },
      { storeSubjects: true },
    ]) {
      const again = await openStep("scope", { ...ready, ...saved });
      expect(part().open, JSON.stringify(saved)).toBe(true);
      again.unmount();
    }
  });

  it("api_new_21_wrong_csv_rows_block_the_step", async () => {
    const pairs = ["Row 3: the source mailbox a@old.com is there twice."];
    const page = await openStep("scope", { ...ready, excludeFolders: [["Archive"]] }, {
      "PUT /scope": () => refusal(400, "INVALID_CSV", "The file has mistakes. Correct it, then choose it again.", { pairs }),
    });
    await userEvent.click(screen.getByRole("radio", { name: /^Many mailboxes/ }));
    const file = csv();
    await userEvent.upload(screen.getByLabelText("CSV file"), file);
    await userEvent.click(read());
    expect(await screen.findByRole("alert")).toHaveTextContent(pairs[0]);
    expect(page.step()).toBe("scope");
    expect(page.sent()).toHaveLength(1);
    const [call, body] = page.sent()[0] as readonly [string, FormData];
    expect(call).toBe("PUT /scope");
    expect([...body.keys()]).toEqual(["file", "scope"]);
    expect(body.get("file")).toMatchObject({ name: "pairs.csv", size: file.size });
    expect(JSON.parse(body.get("scope") as string)).toEqual({ ...plain, isBatch: true, excludeFolders: [["Archive"]], sourceConnection });

    // The file was corrected and has its old name. A browser reports only a change of the field.
    expect(screen.getByLabelText<HTMLInputElement>("CSV file").files).toHaveLength(1);
    await userEvent.click(screen.getByLabelText("CSV file"));
    expect(screen.getByLabelText<HTMLInputElement>("CSV file").files).toHaveLength(0);
    expect(next()).toBeDisabled();
  });

  it("shows the pairs that the server read from the file before it goes on", async () => {
    const page = await openStep("scope", { ...ready, mode: "reconcile" }, {
      "PUT /scope": (save) => save({ isBatch: true, mailboxCount: 2 }),
      "GET /mailboxes": () => json(200, [mailbox("a"), mailbox("b")]),
      "POST /reconcile": (save) => save({ status: "Running" }),
    });
    fakeEventSource();
    await userEvent.click(screen.getByRole("radio", { name: /^Many mailboxes/ }));
    await userEvent.type(screen.getByLabelText("Source mailbox"), "typed@old.com");
    await userEvent.type(screen.getByLabelText("Destination mailbox"), "typed@new.com{Enter}");
    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    await userEvent.click(read());
    expect(await screen.findByText(address("b@old.com"))).toBeInTheDocument();
    expect(screen.getByText("The file has 2 pairs. Check them below, then go on.")).toHaveFocus();
    expect(page.step()).toBe("scope");
    expect(page.sent()).toHaveLength(1);
    expect(JSON.parse((page.sent()[0][1] as FormData).get("scope") as string)).toMatchObject({ isBatch: true, pairs: [] });
    const remove = screen.getByRole("button", { name: "Remove a@old.com" });
    expect(remove).toHaveTextContent(/^$/);
    expect(remove).toHaveClass("size-8");
    await userEvent.click(remove);
    await userEvent.click(screen.getByRole("button", { name: "Start check and repair" }));
    expect(page.sent().slice(1)).toEqual([
      ["PUT /scope", { ...plain, isBatch: true, pairs: [{ sourceMailbox: "b@old.com", destMailbox: "b@new.com" }] }],
      ["POST /reconcile", undefined],
    ]);
    await waitFor(() => expect(page.step()).toBe("run"));
  });

  it("never sends an empty list because the saved one could not be read", async () => {
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await openStep("scope", { ...ready, isBatch: true }, { "GET /mailboxes": () => answer() });
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(next()).toBeDisabled();
    await userEvent.type(screen.getByLabelText("Source mailbox"), "b@old.com");
    await userEvent.type(screen.getByLabelText("Destination mailbox"), "b@new.com{Enter}");
    expect(screen.getByRole("button", { name: "Add pair" })).toBeDisabled();
    expect(screen.queryByRole("table")).not.toBeInTheDocument();
    expect(next()).toBeDisabled();
    answer = () => json(200, [mailbox("a")]);
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText(address("a@old.com"))).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Add pair" }));
    expect(screen.getAllByRole("button", { name: /^Remove/ })).toHaveLength(2);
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

  it("f1_a_password_field_for_each_pair", async () => {
    // `canBatch` of this source is false, which says only that no one secret opens every mailbox.
    const page = await openStep("scope", ready, { "PUT /scope": (save) => save({}) });
    await many();
    await addPair("a");
    await addPair("b");
    for (const user of ["a", "b"]) {
      expect(passwordOf(user)).toHaveAttribute("type", "password");
      expect(passwordOf(user)).toHaveAttribute("autocomplete", "new-password");
      expect(passwordOf(user)).toHaveValue("");
    }
    expect(screen.getByText("Passwords are kept encrypted and deleted when the run ends.")).toBeInTheDocument();
    await userEvent.type(passwordOf("b")!, " pw-b ");
    expect(document.body.innerHTML).not.toContain("pw-b"); // not in a `value` attribute
    await userEvent.click(next());
    expect(page.sent()).toEqual([["PUT /scope", {
      ...plain, isBatch: true, sourceConnection,
      pairs: [{ sourceMailbox: "a@old.com", destMailbox: "a@new.com" }, { sourceMailbox: "b@old.com", destMailbox: "b@new.com", sourceSecret: " pw-b " }],
    }]]);
    page.unmount();

    const one = await openStep("scope", impersonation, { "PUT /scope": (save) => save({}) });
    await many();
    await addPair("a");
    expect(passwordOf("a")).not.toBeInTheDocument();
    expect(screen.queryByText(/^Passwords are kept/)).not.toBeInTheDocument();
    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    await waitFor(() => expect(read()).toBeEnabled());
    await userEvent.click(read());
    const scope = (one.sent()[0][1] as FormData).get("scope") as string;
    expect(JSON.parse(scope)).toEqual({ ...plain, isBatch: true });
  });

  it("keeps each password with its pair when another pair is removed", async () => {
    const page = await openStep("scope", ready, { "PUT /scope": (save) => save({}) });
    await many();
    for (const user of ["a", "b", "c"]) await addPair(user);
    await userEvent.type(passwordOf("a")!, "pw-a");
    await userEvent.type(passwordOf("c")!, "pw-c");
    await userEvent.click(screen.getByRole("button", { name: "Remove a@old.com" }));
    expect(passwordOf("b")).toHaveValue("");
    await userEvent.click(next());
    expect((page.sent()[0][1] as ScopeRequest).pairs).toEqual([
      { sourceMailbox: "b@old.com", destMailbox: "b@new.com" },
      { sourceMailbox: "c@old.com", destMailbox: "c@new.com", sourceSecret: "pw-c" },
    ]);
  });

  it("puts the refusal of a pair without a password at its field", async () => {
    const pairs = ["No password for 'b@old.com' at row 2.", "Row 3: a mailbox address is not valid."];
    await openStep("scope", ready, { "PUT /scope": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { pairs }) });
    await many();
    for (const user of ["a", "b", "c"]) await addPair(user);
    await userEvent.type(passwordOf("a")!, "pw-a");
    await userEvent.click(next());
    await waitFor(() => expect(passwordOf("b")).toHaveFocus());
    expect(passwordOf("b")).toHaveAccessibleDescription("Type the password of this mailbox.");
    expect(passwordOf("a")).toHaveValue("pw-a");
    expect(passwordOf("a")).not.toHaveAttribute("aria-invalid");
    expect(screen.getAllByRole("alert")[0]).toHaveTextContent(pairs[1]);
    expect(screen.getAllByRole("alert")[0]).not.toHaveTextContent("No password for");
  });

  it("says which passwords are saved, only while the server has them", async () => {
    const list = (hasSecret: boolean) => ({
      "GET /mailboxes": () => json(200, [mailbox("a", { hasSecret }), mailbox("b"), mailbox("c", { source: "Alice@example.com" })]),
    });
    const saved = list(true);
    const page = await openStep("scope", { ...ready, isBatch: true }, saved);
    await waitFor(() => expect(passwordOf("a")).toHaveAccessibleDescription("Password saved. Type only to change it."));
    expect(passwordOf("a")).toHaveValue("");
    expect(passwordOf("a")).toHaveAttribute("placeholder", "Saved");
    expect(passwordOf("b")).not.toHaveAccessibleDescription();
    expect(passwordOf("b")).not.toHaveAttribute("placeholder");
    expect(screen.getByLabelText("Password for Alice@example.com")).toHaveAccessibleDescription(ofStep3);
    await addPair("d");
    expect(passwordOf("d")).not.toHaveAccessibleDescription();
    page.unmount();

    const gone = { from: { ...workmail, hasSecret: false }, to: m365 };
    const later = await openStep("scope", { ...ready, isBatch: true, connections: gone }, list(false));
    await waitFor(() => expect(passwordOf("a")).toBeInTheDocument());
    expect(passwordOf("a")).not.toHaveAccessibleDescription();
    expect(screen.getByLabelText("Password for Alice@example.com")).not.toHaveAccessibleDescription();
    later.unmount();

    // Its password was typed in the step before.
    await openStep("scope", ready);
    await many();
    await userEvent.type(screen.getByLabelText("Source mailbox"), "ALICE@example.com");
    await userEvent.type(screen.getByLabelText("Destination mailbox"), "a@new.com{Enter}");
    expect(screen.getByLabelText("Password for ALICE@example.com")).toHaveAccessibleDescription(ofStep3);
  });

  it("sends the source connection that the page had before the first password was typed", async () => {
    const other = { from: { ...workmail, settings: { ...workmail.settings, region: "us-east-1" } }, to: m365 };
    const page = await openStep("scope", ready, {
      "PUT /scope": (save) => save({ isBatch: true, mailboxCount: 2, connections: other }),
      "GET /mailboxes": () => json(200, [mailbox("a"), mailbox("b")]),
    });
    await many();
    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    await waitFor(() => expect(read()).toBeEnabled());
    await userEvent.click(read());
    await userEvent.type(await screen.findByLabelText("Password for a@old.com"), "pw-a");
    await userEvent.click(next());
    await waitFor(() => expect(page.sent()).toHaveLength(2));
    expect((page.sent()[1][1] as ScopeRequest).sourceConnection).toEqual(sourceConnection);
  });

  it("offers an empty CSV file with the right header", async () => {
    const page = await openStep("scope", ready);
    await many();
    const header = () => decodeURIComponent(screen.getByRole<HTMLAnchorElement>("link", { name: /empty CSV file/ }).href.split(",").slice(1).join(","));
    expect(screen.getByRole("link", { name: /empty CSV file/ })).toHaveAttribute("download", "mailboxes.csv");
    expect(header()).toBe("source_mailbox,destination_mailbox,source_password\r\n");
    expect(screen.getByLabelText("CSV file")).toHaveAccessibleDescription(/^Three columns: source_mailbox, destination_mailbox and source_password\./);
    page.unmount();
    await openStep("scope", impersonation);
    await many();
    expect(header()).toBe("source_mailbox,destination_mailbox\r\n");
    expect(screen.getByLabelText("CSV file")).toHaveAccessibleDescription(/^Two columns: source_mailbox and destination_mailbox\./);
  });

  it("sends what the file held when it was chosen", async () => {
    const page = await openStep("scope", ready, { "PUT /scope": () => refusal(400, "INVALID_CSV", "No.", { pairs: ["Row 2: a mailbox is missing."] }) });
    await many();
    // A browser refuses to send a file that was changed on disk after it was chosen.
    const file = csv();
    await userEvent.upload(screen.getByLabelText("CSV file"), file);
    await waitFor(() => expect(read()).toBeEnabled());
    await userEvent.click(read());
    const sent = (page.sent()[0][1] as FormData).get("file") as File;
    expect(sent).not.toBe(file);
    expect([sent.name, await sent.text()]).toEqual(["pairs.csv", await file.text()]);

    const broken = csv();
    broken.arrayBuffer = () => Promise.reject(new DOMException("changed", "NotReadableError"));
    await userEvent.upload(screen.getByLabelText("CSV file"), broken);
    expect(await screen.findByText("The browser cannot read this file. Choose it again.")).toBeInTheDocument();
    expect(next()).toBeDisabled();
  });

  it("does not save the old list in place of a file that is still being read or cannot be read", async () => {
    const page = await openStep("scope", { ...ready, isBatch: true }, { "GET /mailboxes": () => json(200, [mailbox("a")]), "PUT /scope": (save) => save({}) });
    await waitFor(() => expect(passwordOf("a")).toBeInTheDocument());
    const slow = csv();
    let end = () => {};
    slow.arrayBuffer = () => new Promise((_, refuse) => { end = () => refuse(new DOMException("gone", "NotReadableError")); });
    await userEvent.upload(screen.getByLabelText("CSV file"), slow);
    await userEvent.click(next());
    end();
    await screen.findByText("The browser cannot read this file. Choose it again.");
    await userEvent.click(next());
    expect(page.sent()).toEqual([]);
    await userEvent.click(screen.getByLabelText("CSV file")); // without a file the list counts again
    await userEvent.click(next());
    await waitFor(() => expect(page.sent()).toHaveLength(1));
  });

  it("shows the refused mailboxes first, with the reason of the scan, until the list is saved again", async () => {
    let list = [
      mailbox("a", { hasSecret: true }),
      mailbox("c", { hasSecret: true, error: { ...authFailed, code: "GRAPH_NOT_FOUND", diagnosis: "The mailbox was not found." } }),
      mailbox("b", { hasSecret: true, error: authFailed }),
    ];
    const page = await openStep("scope", { ...ready, isBatch: true }, {
      "GET /mailboxes": () => json(200, list),
      "PUT /scope": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { pairs: ["No password for 'c@old.com' at row 2."] }),
    });
    await waitFor(() => expect(sources()).toEqual(["b@old.com", "c@old.com", "a@old.com"]));
    expect(passwordOf("b")).toHaveAccessibleDescription("The mail server refused the sign-in. Type the right password.");
    expect(passwordOf("b")).not.toHaveAttribute("placeholder");
    // Its password is not what is wrong.
    expect(passwordOf("c")).toHaveAccessibleDescription("Password saved. Type only to change it.");
    // It is about the new mailbox.
    expect(screen.getByRole("cell", { name: /c@new\.com/ })).toHaveTextContent("The mailbox was not found.");
    expect(screen.getByRole("cell", { name: /^c@old\.com/ })).toHaveTextContent(/^c@old\.com$/);
    expect(screen.getByText("The mail server refused 1 mailbox. It stands first.")).toHaveClass("text-error");
    expect(passwordOf("b")).toHaveClass("border-destructive");
    expect(screen.getByText("The mail server refused the sign-in. Type the right password.")).toHaveClass("text-error");
    expect(passwordOf("b")).not.toHaveAttribute("aria-invalid");
    expect(passwordOf("b")).not.toHaveFocus();
    expect(passwordOf("c")).not.toHaveClass("border-destructive");
    // The old reason does not take the focus from the field that is refused now.
    await userEvent.click(next());
    await waitFor(() => expect(passwordOf("c")).toHaveFocus());
    page.unmount();

    list = list.map((box) => ({ ...box, error: null })); // as the server has it after a save
    await openStep("scope", { ...ready, isBatch: true }, { "GET /mailboxes": () => json(200, list) });
    await waitFor(() => expect(sources()).toEqual(["a@old.com", "c@old.com", "b@old.com"]));
    expect(screen.queryByText(/refused|was not found/)).not.toBeInTheDocument();
  });

  it("puts a reason at the old mailbox when it is not one of the new provider alone", async () => {
    const bad = (code: string) => [mailbox("a", { error: { ...authFailed, code, diagnosis: "Not found." } })];
    const imap = { from: { ...workmail, auth: "WorkMailImpersonation" as const }, to: { ...workmail } };
    for (const [connections, code] of [[ready.connections!, "IMAP_UNAVAILABLE"], [ready.connections!, "UNKNOWN_ERROR"], [imap, "IMAP_FOLDER_NOT_FOUND"]] as const) {
      const page = await openStep("scope", { ...ready, isBatch: true, mailboxCount: 1, connections }, { "GET /mailboxes": () => json(200, bad(code)) });
      expect(await screen.findByRole("cell", { name: /^a@old\.com/ })).toHaveTextContent("Not found.");
      expect(screen.getAllByText("Not found.")).toHaveLength(1);
      page.unmount();
    }
  });

  it("does not ask for the password of the old mailbox when the new one of the same provider refused", async () => {
    const at = (side: string) => ({ ...authFailed, detail: `imap:auth-failed:${side}`, diagnosis: `The ${side} was refused.` });
    const list = [
      mailbox("a", { hasSecret: true, dest: "all@new.com", error: at("new-mailbox") }),
      mailbox("b", { hasSecret: true, dest: "all@new.com", error: at("old-mailbox") }),
    ];
    const connections = { from: workmail, to: { ...workmail, settings: { ...workmail.settings, accountEmail: "all@new.com" } } };
    await openStep("scope", { ...ready, to: "imap", isBatch: true, connections }, { "GET /mailboxes": () => json(200, list) });
    await waitFor(() => expect(sources()).toEqual(["b@old.com", "a@old.com"]));
    expect(passwordOf("b")).toHaveAccessibleDescription("The old-mailbox was refused. Type the right password.");
    expect(passwordOf("a")).toHaveAccessibleDescription("Password saved. Type only to change it.");
    expect(screen.getByText("The new-mailbox was refused.").closest("td")).toHaveTextContent("all@new.com");
    expect(screen.getByText("The mail server refused 1 mailbox. It stands first.")).toBeInTheDocument();
  });

  it("hides the list while a file is chosen, and brings back what was typed", async () => {
    const list = [mailbox("a"), mailbox("b")];
    const page = await openStep("scope", { ...ready, isBatch: true, mailboxCount: 2 }, { "GET /mailboxes": () => json(200, list) });
    await waitFor(() => expect(passwordOf("a")).toBeVisible());
    await userEvent.type(passwordOf("a")!, "pw-a");
    await userEvent.type(screen.getByLabelText("Source mailbox"), "half@old.com");
    const file = screen.getByLabelText("CSV file");
    const hidden = () => [screen.getByLabelText("Source mailbox"), screen.getByLabelText("Destination mailbox"), passwordOf("a")!, screen.getByText("Add pair")];
    await userEvent.upload(file, csv());
    const says = await screen.findByText("pairs.csv replaces the 2 pairs of the list when you press Read the file.");
    expect(says).toHaveAttribute("role", "status");
    for (const part of hidden()) expect(part).not.toBeVisible();
    expect(file).toHaveFocus();
    await userEvent.click(file); // as a browser does it when the choice is cancelled
    for (const part of hidden()) expect(part).toBeVisible();
    expect(says).toBeEmptyDOMElement();
    expect(passwordOf("a")).toHaveValue("pw-a");
    expect(screen.getByLabelText("Source mailbox")).toHaveValue("half@old.com");
    await userEvent.clear(screen.getByLabelText("Source mailbox"));
    await addPair("c");
    await userEvent.upload(file, csv());
    expect(await screen.findByText("pairs.csv replaces the 3 pairs of the list when you press Read the file.")).toBeInTheDocument();
    page.unmount();

    await openStep("scope", ready);
    await many();
    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    expect(await screen.findByText("The pairs of pairs.csv appear here when you press Read the file.")).toBeInTheDocument();
  });

  it("forgets the file with its field, and what was said about the file before", async () => {
    const list = [mailbox("a", { hasSecret: true }), mailbox("b", { hasSecret: true })];
    await openStep("scope", { ...ready, isBatch: true, mailboxCount: 2 }, { "GET /mailboxes": () => json(200, list), "PUT /scope": (save) => save({}) });
    await waitFor(() => expect(passwordOf("a")).toBeVisible());
    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    await screen.findByText(/^pairs\.csv replaces/);
    await userEvent.click(screen.getByRole("radio", { name: /^One mailbox/ }));
    await many();
    expect(screen.queryByText(/pairs\.csv/)).not.toBeInTheDocument();
    expect(passwordOf("a")).toBeVisible();
    expect(next()).toBeEnabled();

    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    await waitFor(() => expect(read()).toBeEnabled());
    await userEvent.click(read());
    const notice = "The file has 2 pairs. Check them below, then go on.";
    expect(await screen.findByText(notice)).toBeInTheDocument();
    await userEvent.upload(screen.getByLabelText("CSV file"), csv("other.csv"));
    await screen.findByText(/^other\.csv replaces/);
    expect(screen.queryByText(notice)).not.toBeInTheDocument();
  });

  it("knows after a refusal that the password of step 3 was typed again in another window", async () => {
    const connected = (hasSecret: boolean, region: string) => ({ from: { ...workmail, hasSecret, settings: { ...workmail.settings, region } }, to: m365 });
    const list = [mailbox("a", { source: "Alice@example.com" })];
    let connections = connected(false, "eu-west-1");
    await openStep("scope", { ...ready, isBatch: true, connections }, {
      "GET ": () => json(200, aMigration({ ...ready, isBatch: true, connections })),
      "GET /mailboxes": () => json(200, list),
      "PUT /scope": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { pairs: [CHANGED] }),
    });
    const field = () => screen.findByLabelText("Password for Alice@example.com");
    await userEvent.type(await field(), "pw-1");
    expect(await field()).not.toHaveAccessibleDescription();
    connections = connected(true, "us-east-1");
    await userEvent.click(next());
    expect(await screen.findByRole("alert")).toHaveTextContent(CHANGED);
    expect(await field()).toHaveAccessibleDescription(ofStep3);
  });

  it("takes the source connection of another window before the passwords are typed again", async () => {
    const other = { from: { ...workmail, settings: { ...workmail.settings, region: "us-east-1" } }, to: m365 };
    let connections = ready.connections;
    let list = [mailbox("b", { hasSecret: true })];
    const job = () => aMigration({ ...ready, isBatch: true, connections });
    const page = await openStep("scope", { ...ready, isBatch: true }, {
      "GET ": () => json(200, job()), "GET /mailboxes": () => json(200, list),
      "PUT /scope": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { pairs: [CHANGED] }),
    });
    await waitFor(() => expect(passwordOf("b")).toHaveAttribute("placeholder", "Saved"));
    await addPair("new");
    await userEvent.type(passwordOf("b")!, "pw-1");
    [connections, list] = [other, [mailbox("b")]];
    await userEvent.click(next());
    expect(await screen.findByRole("alert")).toHaveTextContent(CHANGED);
    expect(passwordOf("b")).toHaveValue("");
    expect(passwordOf("b")).not.toHaveAccessibleDescription();
    expect(sources()).toEqual(["b@old.com", "new@old.com"]); // a pair that nobody saved yet stays
    await userEvent.type(passwordOf("b")!, "pw-2");
    await userEvent.click(next());
    await waitFor(() => expect(page.sent()).toHaveLength(2));
    const sent = page.sent().map(([, body]) => body as ScopeRequest);
    expect(sent.map((scope) => scope.sourceConnection?.settings.region)).toEqual(["eu-west-1", "us-east-1"]);
    expect(sent[1].pairs[0].sourceSecret).toBe("pw-2");

    // The passwords of a file were for the old server too.
    await userEvent.upload(screen.getByLabelText("CSV file"), csv());
    await userEvent.click(read());
    await waitFor(() => expect(screen.getByLabelText<HTMLInputElement>("CSV file").files).toHaveLength(0));
    expect(next()).toBeInTheDocument();
  });

  it("says that the list goes when a saved batch becomes one mailbox", async () => {
    const gone = "The list with its passwords is removed when you continue.";
    const saved = { "GET /mailboxes": () => json(200, [mailbox("a")]) };
    const page = await openStep("scope", { ...ready, isBatch: true }, saved);
    expect(screen.queryByText(gone)).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("radio", { name: /^One mailbox/ }));
    expect(screen.getByText(gone)).toBeInTheDocument();
    page.unmount();
    const one = await openStep("scope", { ...impersonation, isBatch: true }, saved);
    await userEvent.click(screen.getByRole("radio", { name: /^One mailbox/ }));
    expect(screen.getByText("The list is removed when you continue.")).toBeInTheDocument();
    one.unmount();
    await openStep("scope", ready);
    await many();
    await userEvent.click(screen.getByRole("radio", { name: /^One mailbox/ }));
    expect(screen.queryByText(gone)).not.toBeInTheDocument();
  });

  it("names a pair without a password that has no field here", async () => {
    const pairs = ["No password for 'u200@old.com' at row 201."];
    await openStep("scope", { ...ready, isBatch: true }, {
      "GET /mailboxes": () => json(200, Array.from({ length: 201 }, (_, n) => mailbox(`u${n}`))),
      "PUT /scope": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { pairs }),
    });
    const long = await screen.findByText("The first 200 of 201 pairs. All are part of the migration.");
    const table = screen.getByRole("table");
    for (const text of [long, screen.getByText("The passwords of the others can only come from a CSV file.")]) {
      expect(text.compareDocumentPosition(table)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    }
    await userEvent.click(next());
    expect(await screen.findByRole("alert")).toHaveTextContent(pairs[0]);
  });

  it("counts the pairs, and after a refusal the ones without a password", async () => {
    let pairs = [1, 3].map((n) => `No password for 'x' at row ${n}.`);
    const page = await openStep("scope", ready, {
      "PUT /scope": (save) => (pairs.length ? refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { pairs }) : save({})),
    });
    await many();
    for (const user of ["a", "b", "c"]) await addPair(user);
    const status = screen.getByText("3 pairs").closest("[role=status]")!;
    await userEvent.click(next());
    await waitFor(() => expect(status).toHaveTextContent("2 mailboxes have no password. Their fields are marked below."));
    pairs = pairs.slice(0, 1);
    await userEvent.click(next());
    await waitFor(() => expect(status).toHaveTextContent("1 mailbox has no password. Its field is marked below."));
    pairs = [];
    await userEvent.click(next());
    await waitFor(() => expect(page.step()).toBe("review"));
  });

  it("keeps the place in the list when a pair is removed", async () => {
    await openStep("scope", ready);
    await many();
    for (const user of ["a", "b", "c"]) await addPair(user);
    const remove = (user: string) => screen.getByRole("button", { name: `Remove ${user}@old.com` });
    await userEvent.click(remove("b"));
    expect(remove("c")).toHaveFocus();
    expect(screen.getByText("b@old.com removed.").closest("[role=status]")).toHaveTextContent("2 pairs");
    await userEvent.click(remove("c"));
    expect(remove("a")).toHaveFocus();
    await userEvent.click(remove("a"));
    expect(screen.getByLabelText("Source mailbox")).toHaveFocus();
    expect(screen.getByText("a@old.com removed.")).toBeInTheDocument();
    await addPair("d");
    expect(screen.queryByText(/ removed\.$/)).not.toBeInTheDocument();
  });

  it("says whose password it is, and what a file replaces", async () => {
    await openStep("scope", ready);
    await many();
    await addPair("a");
    expect(screen.getByRole("columnheader", { name: "Password of the source mailbox" })).toBeInTheDocument();
    expect(within(screen.getByRole("table")).getByText("Password of the source mailbox", { selector: "label" })).toBeInTheDocument();
    expect(screen.getByLabelText("CSV file")).toHaveAccessibleDescription(
      /\. Up to 5 MiB and 10,000 pairs\. The file replaces the whole list below, with the passwords typed there\.$/,
    );
  });
});
