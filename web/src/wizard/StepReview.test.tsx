import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Explained, IssueType, Migration, PreflightIssue, RemediationAction } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMailbox, aMigration } from "../test/fixtures";
import { aPlan, anIssue, authFailed, m365, openStep, ready, soon, workmail } from "../test/wizard";

const waiting = { ...ready, status: "AwaitingApproval" } as const;
const two = [
  anIssue(),
  // The recommended answer is not always the first one.
  anIssue({ id: "i2", path: ["Work", "Rechnungen? 2024"], options: ["RenameFolder", "SanitizeFolderName"] }),
];
const CLEAN = "Replace what is not allowed with _";
const start = () => screen.getByRole("button", { name: "Start migration" });
const item = (path: string) => within(screen.getByText(path).closest("li")!);

describe("StepReview", () => {
  afterEach(() => { vi.unstubAllGlobals(); vi.useRealTimers(); });

  it("g18_the_choice_for_each_folder_is_sent_with_its_name", async () => {
    fakeEventSource();
    const page = await openStep("review", waiting, {
      "GET /preflight": () => json(200, aPlan({ issues: two })),
      "POST /approve": (save) => save({ status: "Running" }),
    });
    await screen.findByText("Work › Rechnungen? 2024");
    for (const choice of screen.getAllByRole("combobox")) expect(choice).toHaveDisplayValue(CLEAN);
    expect(screen.getByText("2 notes from the scan. Each choice already has the recommended answer, so you can start now or change an answer."))
      .toBeInTheDocument();
    await userEvent.selectOptions(item("Work › Rechnungen? 2024").getByRole("combobox"), "Rename");
    expect(start()).toBeDisabled();
    // Once, and without the sentence about the recommended answer.
    const intro = "2 notes from the scan. 1 needs a new name before you can start: Work › Rechnungen? 2024.";
    expect(screen.getAllByText(/Work › Rechnungen\? 2024/).map((text) => text.textContent)).toEqual([intro, "Work › Rechnungen? 2024"]);
    expect(screen.getByText(/^The scan has ended/)).toHaveTextContent(/^The scan has ended\. 2 notes\. 1 needs a new name before you can start\.$/);
    await userEvent.type(screen.getByLabelText(/^New name/), "  ");
    expect(start()).toBeDisabled();
    await userEvent.clear(screen.getByLabelText(/^New name/));
    await userEvent.type(screen.getByLabelText(/^New name/), " Rechnungen 2024 ");
    await userEvent.click(start());
    expect(page.sent()).toEqual([["POST /approve", {
      scanNo: 1,
      resolutions: [
        { issueId: "i1", action: "SanitizeFolderName" },
        { issueId: "i2", action: "RenameFolder", newName: "Rechnungen 2024" },
      ],
    }]]);
    await waitFor(() => expect(page.step()).toBe("run"));
  });

  it("uses the recommended choice for all, and starts nothing by itself", async () => {
    const page = await openStep("review", { ...waiting, isBatch: true, mailboxCount: 2 }, {
      "GET /preflight": () => json(200, aPlan({ issues: two })), "POST /approve": (save) => save({ status: "Running" }),
      "GET /mailboxes": () => json(200, [aMailbox()]),
    });
    await screen.findByText("Work › Rechnungen? 2024");
    expect(screen.queryByRole("button", { name: "Use the recommended choice for all" })).not.toBeInTheDocument(); // nothing was changed yet
    await userEvent.selectOptions(item("Work › Rechnungen? 2024").getByRole("combobox"), "Rename");
    expect(item("Work › Rechnungen? 2024").getByRole("combobox")).toHaveDisplayValue("Rename");
    await userEvent.click(screen.getByRole("button", { name: "Use the recommended choice for all" }));
    for (const box of screen.getAllByRole("combobox")) expect(box).toHaveDisplayValue(CLEAN);
    expect(screen.getByText("Every note has the recommended choice.")).toHaveAttribute("role", "status");
    expect(screen.getByRole("button", { name: "Use the recommended choice for all" })).toHaveFocus();
    expect(page.sent()).toEqual([]);
    await userEvent.selectOptions(item("Work › Rechnungen? 2024").getByRole("combobox"), "Rename");
    expect(screen.queryByText("Every note has the recommended choice.")).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Use the recommended choice for all" }));
    await userEvent.click(start());
    expect(page.sent()).toEqual([["POST /approve", { scanNo: 1, resolutions: two.map(({ id }) => ({ issueId: id, action: "SanitizeFolderName" })) }]]);
  });

  it("says what is true after an answer was changed", async () => {
    const ofAll = anIssue({ id: "all", issueType: "ScopeNotFound", path: ["Old"], options: [], recommendedAction: "None" });
    const notes = [1, 2, 3].map((n) => anIssue({ id: `i${n}`, path: [`Folder ${n}`], options: ["SanitizeFolderName", "MergeFolder"] }));
    const FIRST = "Check the note with a warning sign first.";
    const cases: [PreflightIssue[], string[]][] = [
      [notes, ["1 answer changed, the others are the recommended ones. You can start now.", "2 answers changed, the other is the recommended one. You can start now.", "3 answers changed. You can start now."]],
      [[ofAll, ...notes], [`${FIRST} 1 answer changed, the others are the recommended ones.`]],
      [[ofAll, notes[0]], [`${FIRST} 1 answer changed.`]],
    ];
    for (const [issues, texts] of cases) {
      const page = await openStep("review", waiting, { "GET /preflight": () => json(200, aPlan({ issues })) });
      const intro = await screen.findByText(/^\d notes? from the scan/);
      for (const [i, text] of texts.entries()) {
        await userEvent.selectOptions(screen.getAllByRole("combobox")[i], "MergeFolder");
        expect(intro.textContent).toBe(`${issues.length} notes from the scan. ${text}`);
      }
      page.unmount();
    }
  });

  it("keeps a name that was typed for the recommended choice", async () => {
    const rename = anIssue({ id: "r", path: ["Only a name"], options: ["RenameFolder"], recommendedAction: "RenameFolder" });
    const page = await openStep("review", waiting, {
      "GET /preflight": () => json(200, aPlan({ issues: [rename, ...two] })), "POST /approve": (save) => save({ status: "Running" }),
    });
    await userEvent.type(await screen.findByLabelText(/^New name/), "Mine");
    await userEvent.selectOptions(item("Rechnungen: 2024").getByRole("combobox"), "Rename");
    await userEvent.click(screen.getByRole("button", { name: "Use the recommended choice for all" }));
    expect(screen.getByLabelText(/^New name/)).toHaveValue("Mine");
    await userEvent.click(start());
    expect(page.sent()[0][1]).toMatchObject({ resolutions: [{ action: "RenameFolder", newName: "Mine" }, { action: "SanitizeFolderName" }, { action: "SanitizeFolderName" }] });
  });

  it("names the notes that need a new name, and leaves the focus where it was when the scan ends", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const issues = ["Archive", "Offers", "Old", "Mail", "Notes"].map((name) => (
      anIssue({ id: name, path: [name], options: ["RenameFolder"], recommendedAction: "RenameFolder" })
    ));
    const page = await openStep("review", { ...ready, status: "PreFlight" }, { "GET /preflight": () => json(200, aPlan({ issues })) });
    const back = screen.getByRole("link", { name: "Back" });
    back.focus();
    page.save({ status: "AwaitingApproval" });
    await act(soon);
    expect(await screen.findByText("5 notes from the scan. 5 need a new name before you can start: Archive, Offers, Old and 2 more."))
      .toBeInTheDocument();
    expect(back).toHaveFocus();
    expect(start()).toBeDisabled();
  });

  it("starts only with the button, not with Enter in a new name", async () => {
    fakeEventSource();
    const page = await openStep("review", waiting, {
      "GET /preflight": () => json(200, aPlan({ issues: two })), "POST /approve": (save) => save({ status: "Running" }),
    });
    await userEvent.selectOptions((await screen.findAllByRole("combobox"))[0], "Rename");
    await userEvent.type(screen.getByLabelText(/^New name/), "Rechnungen{Enter}");
    expect(page.sent()).toEqual([]);
    await userEvent.click(start());
    expect(page.sent()).toHaveLength(1);
  });

  it("api_new_7_opening_review_starts_a_scan_only_for_a_draft", async () => {
    fakeEventSource();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const plan = { "GET /preflight": () => json(200, aPlan()) };
    const draft = await openStep("review", ready, {
      ...plan, "POST /preflight": (save) => { save({ status: "PreFlight" }); return new Response(null, { status: 202 }); },
    });
    const status = await screen.findByText(/Reading the folders/);
    expect(status).toHaveAttribute("role", "status");
    expect(draft.sent()).toEqual([["POST /preflight", undefined]]);
    await act(soon);
    expect(screen.getByText(/Reading the folders/)).toBeInTheDocument();
    draft.save({ status: "AwaitingApproval" });
    await act(soon);
    expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
    expect(screen.getByText("14 folders")).toBeInTheDocument();
    // The same element, or a screen reader says nothing.
    expect(status).toHaveTextContent("The scan has ended. No issues found.");
    expect(draft.sent()).toHaveLength(1);
    draft.unmount();

    for (const status of ["PreFlight", "AwaitingApproval", "Running"] as const) {
      const page = await openStep("review", { ...ready, status }, plan);
      if (status === "AwaitingApproval") {
        expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
        expect(screen.getByRole("button", { name: "Scan again" })).toBeInTheDocument();
      }
      await waitFor(() => expect(page.step()).toBe(status === "Running" ? "run" : "review"));
      await act(soon);
      expect(page.sent()).toEqual([]);
      page.unmount();
    }

    // A repair has no plan.
    const repair = await openStep("review", { ...ready, mode: "reconcile" });
    await waitFor(() => expect(repair.step()).toBe("scope"));
    expect(repair.sent()).toEqual([]);
  });

  it("does not take a plan that is still being made for an empty one", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let scanning = true;
    await openStep("review", waiting, { "GET /preflight": () => json(200, aPlan({ scanning })) });
    expect(screen.getByText(/Reading the folders/)).toBeInTheDocument();
    expect(screen.queryByText("3,201 messages")).not.toBeInTheDocument();
    scanning = false;
    await act(soon);
    expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
  });

  it("goes on asking when an answer is lost during the scan", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let read = (): Response => { throw new TypeError("Failed to fetch"); };
    const running = { ...ready, status: "PreFlight" } as const;
    let isFirst = true;
    const page = await openStep("review", running, {
      "GET ": () => {
        if (!isFirst) return read();
        isFirst = false;
        return json(200, aMigration(running));
      },
      "GET /preflight": () => json(200, aPlan()),
    });
    await act(soon);
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("The server cannot be reached. This page goes on asking.");
    expect(screen.getByText(/Reading the folders/)).toBeInTheDocument();
    await act(soon);
    expect(page.asked("GET ")).toBe(3);
    expect(alert).toBeInTheDocument();
    read = () => json(200, aMigration({ ...ready, status: "AwaitingApproval" }));
    await act(soon);
    expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it.each<[string, Partial<Migration>]>([["first", ready], ["next", waiting]])("goes on asking when the read after the %s scan is lost", async (_, job) => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let scanNo = 1;
    let isLost = false;
    const page = await openStep("review", job, {
      "GET ": () => {
        if (isLost) throw new TypeError("Failed to fetch");
        return json(200, aMigration({ ...job, ...(scanNo > 1 ? { status: "AwaitingApproval" } : {}) }));
      },
      "GET /preflight": () => json(200, aPlan({ scanNo })),
      "POST /preflight": () => { isLost = true; scanNo += 1; return new Response(null, { status: 202 }); },
    });
    if (job === waiting) await userEvent.click(await screen.findByRole("button", { name: "Scan again" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The server cannot be reached. This page goes on asking.");
    expect(screen.getByText(/Reading the folders/)).toBeInTheDocument();
    await act(soon);
    expect(screen.getByRole("alert")).toBeInTheDocument();
    isLost = false;
    await act(soon);
    expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(page.sent()).toEqual([["POST /preflight", undefined]]);
  });

  it("ends the watching when the person leaves the page", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const page = await openStep("review", { ...ready, status: "PreFlight" });
    await act(soon);
    await userEvent.click(screen.getByRole("link", { name: "Migrations" }));
    await waitFor(() => expect(screen.queryByText(/Reading the folders/)).not.toBeInTheDocument());
    const asked = page.asked("GET ");
    expect(asked).toBeGreaterThan(1);
    for (let i = 0; i < 4; i += 1) await act(soon);
    expect(page.asked("GET ")).toBe(asked);
  });

  it("takes no answer of the watching that comes after the person has left", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const scanning = { ...ready, status: "PreFlight" } as const;
    let read = () => json(200, aMigration(scanning)) as Response | Promise<Response>;
    let finish: (response: Response) => void = () => {};
    const page = await openStep("review", scanning, { "GET ": () => read() });
    read = () => new Promise((resolve) => { finish = resolve; });
    await act(soon);
    const answerLate = finish;
    read = () => json(200, aMigration({ ...ready, status: "Cancelled" }));
    await userEvent.click(screen.getByRole("link", { name: "Back" }));
    await screen.findByText(/^This migration was cancelled/);
    await act(async () => answerLate(json(200, aMigration(scanning))));
    expect(page.step()).toBe("scope");
    expect(screen.getByText(/^This migration was cancelled/)).toBeInTheDocument();
  });

  it("stops asking for a job that is gone, and leads on", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let isFirst = true;
    const running = { ...ready, status: "PreFlight" } as const;
    const page = await openStep("review", running, {
      "GET ": () => {
        if (!isFirst) return refusal(404, "NOT_FOUND", "There is nothing at this address.");
        isFirst = false;
        return json(200, aMigration(running));
      },
    });
    await act(soon);
    expect(screen.getByRole("link", { name: "See where this migration is now" })).toBeInTheDocument();
    expect(screen.queryByText(/Reading the folders/)).not.toBeInTheDocument();
    await act(soon);
    expect(page.asked("GET ")).toBe(2);
  });

  it("says in the first box what is copied", async () => {
    const change = { since: "2024-01-01T00:00:00Z", before: "2026-07-01T00:00:00Z", includeFolders: [["INBOX"], ["Offers", "2024"]], excludeFolders: [["A"], ["B"], ["C", "2019"], ["D"], ["E"], ["F"], ["G"]] };
    const answers = { "GET /preflight": () => json(200, aPlan()) };
    const page = await openStep("review", { ...waiting, ...change }, answers);
    const box = (await screen.findByText("3,201 messages")).closest("div")!;
    expect([...box.querySelectorAll("p")].map((line) => line.textContent)).toEqual([
      "From alice@example.com to alice@example.org", "Only mail since 1 January 2024", "Only mail before 1 July 2026",
      "Only these folders: INBOX, Offers › 2024 (each with all subfolders)", "Not these folders: A, B, C › 2019 and 4 more (each with all subfolders)",
    ]);
    page.unmount();
    const plain = await openStep("review", waiting, answers);
    await screen.findByText("3,201 messages");
    expect(screen.queryByText(/^(Only|Not) /)).not.toBeInTheDocument();
    plain.unmount();
    await openStep("review", { ...waiting, isBatch: true }, answers);
    await screen.findByText("3,201 messages");
    expect(screen.queryByText(/^From .*@/)).not.toBeInTheDocument();
  });

  it.each<[IssueType, RemediationAction, string]>([
    ["IllegalFolderName", "SanitizeFolderName", CLEAN],
    ["ReservedFolderName", "SanitizeFolderName", "Add _ to the name"],
    ["FolderPathTooLong", "SanitizeFolderName", "Shorten the name"],
    ["ReservedFolderName", "MergeFolder", "Use the destination's own folder"],
    ["FolderCollision", "MergeFolder", "Merge both folders into one"],
    ["FolderPathTooLong", "FlattenFolder", "Join deeper levels into one name"],
  ])("says what happens to a %s with %s", async (issueType, action, text) => {
    const issues = [anIssue({ issueType, options: [action], recommendedAction: action })];
    await openStep("review", waiting, { "GET /preflight": () => json(200, aPlan({ issues })) });
    expect(await screen.findByRole("combobox")).toHaveDisplayValue(text);
    expect(screen.getByText("1 note from the scan. It already has the recommended answer, so you can start now or change it.")).toBeInTheDocument();
  });

  it("names the controls of two notes for one folder differently, and marks a refused name at its field", async () => {
    const issues = [anIssue(), anIssue({ id: "i2", issueType: "FolderPathTooLong", description: "The folder name is too long." })];
    await openStep("review", waiting, {
      "GET /preflight": () => json(200, aPlan({ issues })),
      "POST /approve": () => refusal(409, "UNRESOLVED_ISSUES", "Choose an action for every problem first.", { i2: ["Two folders would get this name."] }),
    });
    await screen.findAllByRole("combobox");
    for (const choice of screen.getAllByRole("combobox")) await userEvent.selectOptions(choice, "Rename");
    for (const role of ["combobox", "textbox"]) {
      const [a, b] = screen.getAllByRole(role).map((control) => control.getAttribute("aria-label"));
      expect(a).not.toBe(b);
    }
    const names = screen.getAllByLabelText(/^New name/);
    for (const name of names) await userEvent.type(name, "Rechnungen");
    await userEvent.click(start());
    await waitFor(() => expect(names[1]).toHaveFocus());
    expect(names[1]).toHaveAccessibleDescription("Two folders would get this name.");
    expect(screen.getAllByRole("combobox")[1]).toBeValid();
    // Another answer has no name, so nothing is wrong with it.
    await userEvent.selectOptions(screen.getAllByRole("combobox")[1], "SanitizeFolderName");
    expect(screen.queryByText("Two folders would get this name.")).not.toBeInTheDocument();
  });

  it("scans again on demand, and drops the old choices", async () => {
    let scanNo = 1;
    let scanned: Promise<void> = Promise.resolve();
    const page = await openStep("review", waiting, {
      "GET /preflight": () => json(200, aPlan({ scanNo, issues: two })),
      "POST /preflight": async () => { await scanned; scanNo += 1; return new Response(null, { status: 202 }); },
    });
    await screen.findByText("Rechnungen: 2024");
    const status = screen.getByText("The scan has ended. 2 notes.");
    await userEvent.selectOptions(screen.getAllByRole("combobox")[0], "Rename");
    await userEvent.click(screen.getByRole("button", { name: "Use the recommended choice for all" }));
    let finish = () => {};
    scanned = new Promise((resolve) => { finish = resolve; });
    await userEvent.click(screen.getByRole("button", { name: "Scan again" }));
    expect(status).toHaveTextContent(/^Reading the folders/);
    await act(async () => finish());
    await waitFor(() => expect(page.asked("GET /preflight")).toBe(2));
    expect((await screen.findAllByRole("combobox"))[0]).toHaveDisplayValue(CLEAN);
    expect(screen.queryByText("Every note has the recommended choice.")).not.toBeInTheDocument(); // that was the plan before
    expect(status).toHaveTextContent("The scan has ended. 2 notes.");
    // The button is gone while the scan runs, the focus is not.
    expect(screen.getByRole("heading", { name: "Review the plan" })).toHaveFocus();
  });

  it("says why a scan failed, and scans again only on demand", async () => {
    const page = await openStep("review", { ...ready, error: authFailed }, {
      "POST /preflight": (save) => { save({ status: "PreFlight", error: null }); return new Response(null, { status: 202 }); },
    });
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(authFailed.diagnosis);
    expect(alert).toHaveTextContent(authFailed.suggestion);
    expect(page.sent()).toEqual([]);
    for (const [name, step] of [["Check the source connection", "connect/from"], ["Check the destination connection", "connect/to"]]) {
      expect(screen.getByRole("link", { name })).toHaveAttribute("href", expect.stringMatching(new RegExp(`/${step}$`)));
    }
    await userEvent.click(screen.getByRole("button", { name: "Scan again" }));
    expect(await screen.findByText(/Reading the folders/)).toBeInTheDocument();
    expect(page.sent()).toHaveLength(1);
  });

  const correct = "Correct the mailboxes or their passwords";
  const WAIT = "Wait a few minutes, then press Scan again.";
const CREATE = "Check the address. When it is right, create the mailbox first, then press Scan again.";
  const away: Explained = { code: "IMAP_UNAVAILABLE", detail: "imap:timeout", diagnosis: "The mail server could not be reached.", suggestion: "The run tries again.", helpUrl: null };
  const notScanned = (errors: (Explained | null)[]) => openStep("review", { ...ready, isBatch: true, mailboxCount: errors.length, error: errors.find(Boolean) }, {
    "GET /mailboxes": () => json(200, errors.map((error, n) => aMailbox({ id: `m${n}`, source: `u${n + 1}@old.example.com`, dest: `u${n + 1}@new.example.com`, error }))),
  });

  const pairOf = (n: number) => `u${n}@old.example.com to u${n}@new.example.com`;

  it("names each mailbox of a batch that the scan could not open", async () => {
    const page = await notScanned([null, authFailed, authFailed]);
    const list = await screen.findByRole("list", { name: "2 of 3 mailboxes could not be scanned" });
    expect(within(list).getAllByRole("listitem").map((item) => item.textContent)).toEqual([2, 3].map(pairOf));
    // What, why, and what to do, in this order. The reason that all have stands there once.
    const parts = [
      screen.getByText("2 of 3 mailboxes could not be scanned"), screen.getByText(`${authFailed.diagnosis} ${authFailed.suggestion}`), list,
      screen.getByRole("link", { name: correct }), screen.getByRole("button", { name: "Scan again" }),
      screen.getByRole("link", { name: /^Read the guide/ }), screen.getByRole("link", { name: "Check the source connection" }),
    ];
    for (const [i, part] of parts.slice(1).entries()) expect(parts[i].compareDocumentPosition(part)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.getByRole("alert")).toContainElement(parts[0]);
    expect(parts[3]).toHaveAttribute("href", expect.stringMatching(/\/scope$/));
    expect([parts[3], parts[4]].map((button) => button.dataset.variant)).toEqual(["default", "outline"]);
    expect(page.sent()).toEqual([]);
  });

  it("gives each mailbox its own reason when they differ", async () => {
    await notScanned([away, authFailed]);
    const list = await screen.findByRole("list", { name: "2 of 2 mailboxes could not be scanned" });
    expect(within(list).getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      `${pairOf(1)}: ${away.diagnosis} ${WAIT} If it fails again, check the host name, the port and the firewall.`,
      `${pairOf(2)}: ${authFailed.diagnosis} ${authFailed.suggestion}`,
    ]);
    expect(screen.getByRole("link", { name: correct }).dataset.variant).toBe("default");
  });

  it("leads to the destination connection when only the new mailbox refuses", async () => {
    const refused = (side: string): Explained => ({ ...authFailed, detail: `imap:auth-failed:${side}` });
    const [ofOld, ofNew] = [refused("old-mailbox"), refused("new-mailbox")];
    // The list of mailboxes has the address of a mailbox at Microsoft 365, not the account of a mail server.
    const notFound: Explained = { ...authFailed, code: "GRAPH_NOT_FOUND", detail: "graph:404:ErrorNonExistentMailbox:new-mailbox" };
    for (const [errors, step] of [[[ofNew, ofNew], "connect/to"], [[null, ofNew], "connect/to"], [[ofOld, ofNew], "scope"], [[notFound], "scope"]] as const) {
      const page = await notScanned([...errors]);
      const link = await screen.findByRole("link", { name: step === "scope" ? correct : "Correct the destination connection" });
      expect(link).toHaveAttribute("href", expect.stringMatching(new RegExp(`/${step}$`)));
      expect(link.dataset.variant).toBe("default");
      page.unmount();
    }
  });

  it("knows the side of a mail server from the providers when the code does not name it", async () => {
    for (const [from, to, step] of [[m365, workmail, "connect/to"], [workmail, m365, "scope"]] as const) {
      const job = { ...ready, isBatch: true, error: authFailed, connections: { from, to } };
      const page = await openStep("review", job, { "GET /mailboxes": () => json(200, [aMailbox({ error: authFailed })]) });
      const link = await screen.findByRole("link", { name: step === "scope" ? correct : "Correct the destination connection" });
      expect(link).toHaveAttribute("href", expect.stringMatching(new RegExp(`/${step}$`)));
      page.unmount();
    }
  });

  it("says after a scan that nothing tries again by itself", async () => {
    const cases = [
      ["IMAP_UNAVAILABLE", `${WAIT} If it fails again, check the host name, the port and the firewall.`],
      ["GRAPH_TEMPORARY_FAULT", `${WAIT} If it fails again, look at the service status page of Microsoft 365.`],
      ["GMAIL_TEMPORARY_FAULT", `${WAIT} If it fails again, look at the service status page of Google Workspace.`],
      ["IMAP_LIMIT_REACHED", "Ask the mail provider which limit applies, then press Scan again."],
      ["GMAIL_DAILY_LIMIT", "Press Scan again when the limit has ended."],
      ["GRAPH_THROTTLED", WAIT],
      ["SERVER_UNREACHABLE", `${WAIT} If it fails again, check the network and the server.`],
      ["GRAPH_NOT_FOUND", CREATE],
      ["GMAIL_NOT_FOUND", CREATE],
      ["IMAP_FOLDER_NOT_FOUND", away.suggestion], // a folder is no mailbox
      ["OTHER_UNAVAILABLE", WAIT], // not in the table
      ["IMAP_TLS_FAILED", away.suggestion], // waiting does not help
    ];
    // One mailbox, a batch without a reason at a mailbox, and a batch with one.
    for (const where of [{ isBatch: false, boxes: [] }, { isBatch: true, boxes: [false] }, { isBatch: true, boxes: [true] }]) {
      for (const [code, text] of cases) {
        const error = { ...away, code };
        const page = await openStep("review", { ...ready, isBatch: where.isBatch, error }, {
          "GET /mailboxes": () => json(200, where.boxes.map((bad) => aMailbox({ error: bad ? error : null }))),
        });
        const alert = await screen.findByRole("alert");
        expect(alert).toHaveTextContent(text);
        if (text !== away.suggestion) expect(alert).not.toHaveTextContent(away.suggestion);
        page.unmount();
      }
    }
  });

  it("names its own button where the advice of a run says to run or to test again", async () => {
    // Words of the server's catalogue.
    const cases = [
      ["Rename folders with unusual characters, then run again.", "Rename folders with unusual characters, then press Scan again."],
      ["Run again. If it fails again, report the problem with this code.", "Press Scan again. If it fails again, report the problem with this code."],
      ["Check the address of the mailbox, then test again.", "Check the address of the mailbox, then press Scan again."],
      ["Run it again to copy the new mail.", "Press Scan again to copy the new mail."],
      ["If only some messages failed, run the migration again.", "If only some messages failed, press Scan again."],
    ];
    for (const [suggestion, text] of cases) {
      const page = await openStep("review", { ...ready, error: { ...authFailed, code: "OTHER", suggestion } });
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent(text);
      expect(alert).not.toHaveTextContent(suggestion);
      page.unmount();
    }
  });

  it("puts the buttons above a long list of mailboxes", async () => {
    for (const [many, place] of [[5, Node.DOCUMENT_POSITION_FOLLOWING], [6, Node.DOCUMENT_POSITION_PRECEDING]]) {
      const page = await notScanned(Array.from({ length: many }, () => authFailed));
      const list = await screen.findByRole("list", { name: `${many} of ${many} mailboxes could not be scanned` });
      const button = screen.getByRole("link", { name: correct }); // one, not one at each place
      expect(list.compareDocumentPosition(button)).toBe(place);
      expect(screen.getByText(`${authFailed.diagnosis} ${authFailed.suggestion}`).compareDocumentPosition(button)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
      page.unmount();
    }
  });

  it("offers a new scan first when only waiting helps", async () => {
    for (const code of ["IMAP_LIMIT_REACHED", "GRAPH_TEMPORARY_FAULT", "SERVER_UNREACHABLE"]) {
      const page = await notScanned([away, { ...away, code }]);
      const again = await screen.findByRole("button", { name: "Scan again" });
      const link = screen.getByRole("link", { name: correct });
      expect([again.dataset.variant, link.dataset.variant]).toEqual(["default", "outline"]);
      expect(again.compareDocumentPosition(link)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
      page.unmount();
    }
    await notScanned([{ ...away, code: "GRAPH_NOT_FOUND" }]); // it has to be created or corrected first
    expect((await screen.findByRole("link", { name: correct })).dataset.variant).toBe("default");
  });

  it("says why the scan of a batch failed when no mailbox has the reason or the list cannot be read", async () => {
    const batch = { ...ready, isBatch: true, mailboxCount: 1, error: authFailed };
    for (const answer of [() => json(200, [aMailbox()]), () => refusal(500, "INTERNAL", "Something went wrong on the server.")]) {
      const page = await openStep("review", batch, { "GET /mailboxes": answer });
      expect(await screen.findByRole("alert")).toHaveTextContent(authFailed.diagnosis);
      expect(screen.getByRole("link", { name: correct })).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Scan again" })).toBeInTheDocument();
      page.unmount();
    }
  });

  it("says in a batch which mailbox each note is about", async () => {
    const description = "2 mailboxes go into bob@new.com: a@old.com and b@old.com. If this is not what you want, correct the list.";
    const issues = [
      anIssue({ id: "i1", mailboxId: "a", path: ["Outbox"] }),
      anIssue({ id: "i2", mailboxId: "b", path: ["Outbox"], options: ["SanitizeFolderName", "RenameFolder"] }),
      anIssue({ id: "i3", mailboxId: "a", path: ["Sent?"] }),
      anIssue({ id: "i4", mailboxId: "a", issueType: "SharedDestination", path: [], options: [], recommendedAction: "None", count: 2, description }),
      anIssue({ id: "i5", mailboxId: "a", issueType: "ScopeNotFound", path: ["Old"], options: [], recommendedAction: "None", description: "No folder has the name." }),
    ];
    await openStep("review", { ...waiting, isBatch: true, mailboxCount: 2 }, {
      "GET /preflight": () => json(200, aPlan({ issues })),
      "GET /mailboxes": () => json(200, [aMailbox({ id: "a", source: "a@old.com" }), aMailbox({ id: "b", source: "b@old.com" })]),
    });
    const heads = await screen.findAllByRole("heading", { level: 3 });
    expect(heads.map((head) => head.textContent)).toEqual(["a@old.com", "b@old.com"]);
    const cards = (name: string) => within(screen.getByRole("list", { name })).getAllByRole("listitem");
    expect(cards("a@old.com").map((card) => card.querySelector("p")!.textContent)).toEqual(["Outbox", "Sent?"]);
    expect(cards("b@old.com")).toHaveLength(1);
    // These name their mailboxes themselves, so they stand above the first one.
    const shared = screen.getByText(description).closest("li")!;
    expect(shared).toHaveTextContent(/^Several mailboxes, one destination/);
    expect(within(shared).getByRole("link", { name: "Correct the list" })).toHaveAttribute("href", expect.stringMatching(/\/scope$/));
    expect(shared.compareDocumentPosition(heads[0])).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.getByText("Old").compareDocumentPosition(heads[0])).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.queryByText("The whole mailbox")).not.toBeInTheDocument();
    const choice = screen.getByRole("combobox", { name: /^What to do with Outbox in b@old\.com\./ });
    await userEvent.selectOptions(choice, "Rename");
    expect(screen.getByRole("textbox", { name: /^New name for Outbox in b@old\.com\./ })).toBeInTheDocument();
    expect(screen.getByText(/^5 notes from the scan/)).toHaveTextContent("1 needs a new name before you can start: Outbox in b@old.com.");
  });

  it("says which notes to look at first", async () => {
    const ofAll = (id: string) => anIssue({ id, issueType: "ScopeNotFound", path: [id], options: [], recommendedAction: "None" });
    const large = anIssue({ id: "large", issueType: "MessageLarge", severity: "Info", options: [], recommendedAction: "None" });
    const some = [1, 2, 3].map((n) => anIssue({ id: `i${n}`, path: [`Folder ${n}`] }));
    const cases: [PreflightIssue[], string][] = [
      [[ofAll("a"), ofAll("b"), ...some], "5 notes from the scan. Check the 2 notes with a warning sign first. The other 3 already have the recommended answer."],
      [[ofAll("a"), some[0]], "2 notes from the scan. Check the note with a warning sign first. The other one already has the recommended answer."],
      [[ofAll("a"), large, ...some], "5 notes from the scan. Check the note with a warning sign first. The 3 with a choice already have the recommended answer."],
      [[ofAll("a"), large], "2 notes from the scan. Check the note with a warning sign first."],
      [[ofAll("a")], "1 note from the scan. Check it first."],
      [[large], "1 note from the scan."],
      [some, "3 notes from the scan. Each choice already has the recommended answer, so you can start now or change an answer."],
    ];
    for (const [issues, text] of cases) {
      const page = await openStep("review", waiting, { "GET /preflight": () => json(200, aPlan({ issues })) });
      expect((await screen.findByText(/^\d notes? from the scan/)).textContent!.trim()).toBe(text);
      page.unmount();
    }
  });

  it("closes the notes of each mailbox in a long plan, but not what needs an answer", async () => {
    const boxes = [1, 2, 3, 4].map((n) => aMailbox({ id: `m${n}`, source: `u${n}@old.com` }));
    const notes = boxes.flatMap(({ id }) => [1, 2].map((n) => anIssue({ id: `${id}-${n}`, mailboxId: id, path: [`${id}-${n}`] })));
    // Only a note with a choice counts.
    let issues = [...notes.slice(0, 7), anIssue({ id: "info", mailboxId: "m4", path: ["Large"], severity: "Info", options: [] })];
    const answers = { "GET /preflight": () => json(200, aPlan({ issues })), "GET /mailboxes": () => json(200, boxes) };
    const batch = { ...waiting, isBatch: true, mailboxCount: 4 };
    const short = await openStep("review", batch, answers);
    await screen.findByText("m1-1");
    expect(document.querySelector("main details")).toBeNull();
    short.unmount();

    issues = [...notes, anIssue({ id: "stuck", mailboxId: "m4", path: ["No way"], severity: "Blocker", options: [] })];
    await openStep("review", batch, answers);
    await screen.findByText("m1-1");
    const groups = () => [...document.querySelectorAll<HTMLDetailsElement>("main details")];
    const summaries = () => groups().map((group) => group.querySelector("summary")!.textContent);
    expect(groups().map((group) => group.open)).toEqual([false, false, false, true]); // the last one must be solved
    const chosen = "2 notes, recommended answers chosen";
    expect(summaries()).toEqual([`u1@old.com: ${chosen}`, `u2@old.com: ${chosen}`, `u3@old.com: ${chosen}`, "u4@old.com: 3 notes, recommended answers chosen"]);

    const [first] = groups();
    const [box] = within(first).getAllByRole("combobox", { hidden: true });
    await userEvent.selectOptions(box, "Rename");
    expect(summaries()[0]).toBe("u1@old.com: 2 notes, 1 answer changed");
    expect(first.open).toBe(true);
    await userEvent.type(within(first).getByRole("textbox"), "New");
    expect(within(first).getByRole("textbox")).toHaveFocus();
    expect(first.open).toBe(true); // it does not close under the hands of the person
  });

  it("does not start over by itself when the settings changed during the scan", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const page = await openStep("review", { ...ready, status: "PreFlight" });
    page.save({ status: "Draft" });
    await act(soon);
    expect(await screen.findByText(/The settings were changed during the scan/)).toBeInTheDocument();
    expect(page.sent()).toEqual([]);
    expect(screen.getByRole("button", { name: "Scan again" })).toBeInTheDocument();
  });

  it("says how many mailboxes it reads", async () => {
    for (const [mailboxCount, text] of [[40, "Reading the folders of your 40 mailboxes."], [1, "Reading the folders of your mailbox."]] as const) {
      const page = await openStep("review", { ...ready, status: "PreFlight", isBatch: true, mailboxCount });
      expect(await screen.findByText(/^Reading the folders/)).toHaveTextContent(text);
      page.unmount();
    }
  });

  it("goes on after a read that failed", async () => {
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await openStep("review", waiting, { "GET /preflight": () => answer() });
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    answer = () => json(200, aPlan());
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
  });

  it("names folders that are not copied in a note that needs no answer", async () => {
    const description = 'Mail in hidden folders is not copied. Messages: 3. Folders: "Files".';
    const issue = anIssue({ issueType: "HiddenFolders", path: [], options: [], recommendedAction: "None", count: 3, description });
    await openStep("review", waiting, { "GET /preflight": () => json(200, aPlan({ issues: [issue] })) });
    const note = (await screen.findByText(description)).closest("li")!;
    expect(note).toHaveTextContent(`Folders that are not copied${description}`);
    expect(within(note).queryByRole("combobox")).not.toBeInTheDocument();
    expect(start()).toBeEnabled();
  });

  it("is blocked by a problem without a choice, not by one that can be answered", async () => {
    let issue = anIssue({ issueType: "MissingCapability", severity: "Blocker", options: [], recommendedAction: "None", path: [] });
    const answers = { "GET /preflight": () => json(200, aPlan({ issues: [issue] })) };
    const page = await openStep("review", waiting, answers);
    expect(await screen.findByText("Must be solved first")).toBeInTheDocument();
    expect(item("The whole mailbox").queryByRole("combobox")).not.toBeInTheDocument();
    expect(start()).toBeDisabled();
    expect(screen.getByText(/Solve the problems marked/)).toBeInTheDocument();
    expect(screen.getByText("1 note from the scan. 1 must be solved before you can start.")).toBeInTheDocument();
    expect(screen.getByText(/^The scan has ended/)).toHaveTextContent(/^The scan has ended\. 1 note\. 1 must be solved before you can start\.$/);
    page.unmount();

    issue = anIssue({ issueType: "MessageTooLarge", severity: "Blocker", options: ["SkipMessage"], recommendedAction: "SkipMessage" });
    await openStep("review", waiting, answers);
    expect(await screen.findByRole("combobox")).toHaveDisplayValue("Leave these messages out");
    expect(start()).toBeEnabled();
  });

  it("shows a folder that was not found with a sign and the way to the lists, and can start", async () => {
    const issues = [
      anIssue({ issueType: "ScopeNotFound", options: [], recommendedAction: "None", path: ["Projects", "2091"], description: "No folder has this name." }),
      anIssue({ id: "i2" }),
    ];
    await openStep("review", waiting, { "GET /preflight": () => json(200, aPlan({ issues })) });
    await screen.findByText("Projects/2091");
    const [missing, other] = screen.getAllByRole("listitem").filter((entry) => entry.querySelector("p"));
    expect(missing.querySelector("svg")).toBeInTheDocument();
    expect(within(missing).getByRole("link", { name: "Change the folder lists" })).toHaveAttribute("href", expect.stringMatching(/\/scope$/));
    expect(other.querySelector("svg, a")).toBeNull();
    expect(start()).toBeEnabled();
  });

  it("api_new_15_approve_leads_on_from_a_refusal", async () => {
    let scanNo = 1;
    const refusals = [
      refusal(409, "PLAN_CHANGED", "The folders were scanned again."),
      refusal(409, "UNRESOLVED_ISSUES", "Choose an action for every problem first.", { i2: ["Two folders would get this name."] }),
      refusal(409, "CONNECTION_NOT_TESTED", "A connection must be tested again, or its password typed again."),
    ];
    const page = await openStep("review", { ...waiting, connections: { from: { ...workmail, hasSecret: false }, to: m365 } }, {
      "GET /preflight": () => json(200, aPlan({ scanNo, issues: two })),
      "POST /approve": () => { scanNo = 2; return refusals.shift()!; },
    });
    await screen.findByText("Rechnungen: 2024");
    await userEvent.selectOptions(screen.getAllByRole("combobox")[0], "Rename");
    await userEvent.type(screen.getByLabelText(/^New name/), "Old choice");
    await userEvent.click(start());
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The folders were scanned again.");
    await waitFor(() => expect(page.asked("GET /preflight")).toBe(2));
    expect(screen.queryByLabelText(/^New name/)).not.toBeInTheDocument();
    expect(alert).toBeInTheDocument();
    expect(alert.compareDocumentPosition(screen.getByText("Rechnungen: 2024"))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);

    await userEvent.click(start());
    expect(await item("Work › Rechnungen? 2024").findByRole("alert")).toHaveTextContent("Two folders would get this name.");
    expect(item("Work › Rechnungen? 2024").getByRole("combobox")).toHaveFocus();
    expect(page.sent()[1][1]).toMatchObject({ scanNo: 2, resolutions: [{ action: "SanitizeFolderName" }, { action: "SanitizeFolderName" }] });

    await userEvent.click(start());
    expect(await screen.findByRole("link", { name: "Connect the source" })).toHaveAttribute("href", expect.stringMatching(/\/connect\/from$/));
    expect(page.step()).toBe("review");
  });
});
