import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { IssueType, RemediationAction } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration } from "../test/fixtures";
import { aPlan, anIssue, authFailed, m365, openStep, ready, soon, workmail } from "../test/wizard";

const waiting = { ...ready, status: "AwaitingApproval" } as const;
const two = [
  anIssue(),
  // The usual answer is not always the first one.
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
    expect(screen.getByText("2 notes from the scan. Each already has the usual answer, so you can start now or change an answer."))
      .toBeInTheDocument();
    await userEvent.selectOptions(item("Work › Rechnungen? 2024").getByRole("combobox"), "Rename");
    expect(start()).toBeDisabled();
    expect(screen.getByText("Type a new name for: Work › Rechnungen? 2024.")).toBeInTheDocument();
    expect(screen.getByText("2 notes from the scan. Each already has the usual answer. You can change it.")).toBeInTheDocument();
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
    await act(soon);
    expect(page.asked("GET ")).toBe(2);
  });

  it("says in the first box what is copied", async () => {
    const change = { since: "2024-01-01T00:00:00Z", before: "2026-07-01T00:00:00Z", includeFolders: [["A"]], excludeFolders: [["B"]] };
    const answers = { "GET /preflight": () => json(200, aPlan()) };
    const page = await openStep("review", { ...waiting, ...change }, answers);
    const box = (await screen.findByText("3,201 messages")).closest("div")!;
    expect([...box.querySelectorAll("p")].map((line) => line.textContent)).toEqual([
      "From alice@example.com to alice@example.org", "Only mail since 1 January 2024", "Only mail before 1 July 2026",
      "Only the folders in your list", "Without the folders in your list",
    ]);
    page.unmount();
    const plain = await openStep("review", waiting, answers);
    await screen.findByText("3,201 messages");
    expect(screen.queryByText(/^(Only|Without)/)).not.toBeInTheDocument();
    plain.unmount();
    await openStep("review", { ...waiting, isBatch: true }, answers);
    await screen.findByText("3,201 messages");
    expect(screen.queryByText(/^From .*@/)).not.toBeInTheDocument();
  });

  it.each<[IssueType, RemediationAction, string]>([
    ["IllegalFolderName", "SanitizeFolderName", CLEAN],
    ["ReservedFolderName", "SanitizeFolderName", "Add _ to the name"],
    ["FolderPathTooLong", "SanitizeFolderName", "Shorten the name"],
    ["ReservedFolderName", "MergeFolder", "Put the mail into the folder of that name at the destination"],
    ["FolderCollision", "MergeFolder", "Put the mail of both folders into one"],
  ])("says what happens to a %s with %s", async (issueType, action, text) => {
    const issues = [anIssue({ issueType, options: [action], recommendedAction: action })];
    await openStep("review", waiting, { "GET /preflight": () => json(200, aPlan({ issues })) });
    expect(await screen.findByRole("combobox")).toHaveDisplayValue(text);
    expect(screen.getByText("1 note from the scan. It already has the usual answer, so you can start now or change it.")).toBeInTheDocument();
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
    let finish = () => {};
    scanned = new Promise((resolve) => { finish = resolve; });
    await userEvent.click(screen.getByRole("button", { name: "Scan again" }));
    expect(status).toHaveTextContent(/^Reading the folders/);
    await act(async () => finish());
    await waitFor(() => expect(page.asked("GET /preflight")).toBe(2));
    expect((await screen.findAllByRole("combobox"))[0]).toHaveDisplayValue(CLEAN);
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

  it("does not start over by itself when the settings changed during the scan", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const page = await openStep("review", { ...ready, status: "PreFlight" });
    page.save({ status: "Draft" });
    await act(soon);
    expect(await screen.findByText(/The settings were changed during the scan/)).toBeInTheDocument();
    expect(page.sent()).toEqual([]);
    expect(screen.getByRole("button", { name: "Scan again" })).toBeInTheDocument();
  });

  it("goes on after a read that failed", async () => {
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await openStep("review", waiting, { "GET /preflight": () => answer() });
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    answer = () => json(200, aPlan());
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
  });

  it("is blocked by a problem without a choice, not by one that can be answered", async () => {
    let issue = anIssue({ issueType: "MissingCapability", severity: "Blocker", options: [], recommendedAction: "None", path: [] });
    const answers = { "GET /preflight": () => json(200, aPlan({ issues: [issue] })) };
    const page = await openStep("review", waiting, answers);
    expect(await screen.findByText("Must be solved first")).toBeInTheDocument();
    expect(item("The whole mailbox").queryByRole("combobox")).not.toBeInTheDocument();
    expect(start()).toBeDisabled();
    expect(screen.getByText(/Solve the problems marked/)).toBeInTheDocument();
    expect(screen.getByText("1 note from the scan.")).toBeInTheDocument();
    page.unmount();

    issue = anIssue({ issueType: "MessageTooLarge", severity: "Blocker", options: ["SkipMessage"], recommendedAction: "SkipMessage" });
    await openStep("review", waiting, answers);
    expect(await screen.findByRole("combobox")).toHaveDisplayValue("Leave these messages out");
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
