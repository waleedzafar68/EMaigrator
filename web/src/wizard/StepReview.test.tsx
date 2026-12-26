import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aPlan, anIssue, authFailed, m365, openStep, ready, soon, workmail } from "../test/wizard";

const waiting = { ...ready, status: "AwaitingApproval" } as const;
const two = [anIssue(), anIssue({ id: "i2", path: ["Work", "Rechnungen? 2024"] })];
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
    await screen.findByText("Work/Rechnungen? 2024");
    expect(item("Rechnungen: 2024").getByRole("combobox")).toHaveDisplayValue("Clean the name");
    await userEvent.selectOptions(item("Work/Rechnungen? 2024").getByRole("combobox"), "Rename");
    expect(start()).toBeDisabled();
    await userEvent.type(screen.getByLabelText(/^New name/), "  ");
    expect(start()).toBeDisabled();
    await userEvent.clear(screen.getByLabelText(/^New name/));
    await userEvent.type(screen.getByLabelText(/^New name/), "Rechnungen 2024");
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
    expect(await screen.findByText(/Reading the folders/)).toBeInTheDocument();
    expect(draft.sent()).toEqual([["POST /preflight", undefined]]);
    await act(soon);
    expect(screen.getByText(/Reading the folders/)).toBeInTheDocument();
    draft.save({ status: "AwaitingApproval" });
    await act(soon);
    expect(await screen.findByText("3,201 messages")).toBeInTheDocument();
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
  });

  it("scans again on demand, and drops the old choices", async () => {
    let scanNo = 1;
    const page = await openStep("review", waiting, {
      "GET /preflight": () => json(200, aPlan({ scanNo, issues: two })),
      "POST /preflight": () => { scanNo += 1; return new Response(null, { status: 202 }); },
    });
    await screen.findByText("Rechnungen: 2024");
    await userEvent.selectOptions(screen.getAllByRole("combobox")[0], "Rename");
    await userEvent.click(screen.getByRole("button", { name: "Scan again" }));
    await waitFor(() => expect(page.asked("GET /preflight")).toBe(2));
    expect((await screen.findAllByRole("combobox"))[0]).toHaveDisplayValue("Clean the name");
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
    expect(await item("Work/Rechnungen? 2024").findByRole("alert")).toHaveTextContent("Two folders would get this name.");
    expect(item("Work/Rechnungen? 2024").getByRole("combobox")).toHaveFocus();
    expect(page.sent()[1][1]).toMatchObject({ scanNo: 2, resolutions: [{ action: "SanitizeFolderName" }, { action: "SanitizeFolderName" }] });

    await userEvent.click(start());
    expect(await screen.findByRole("link", { name: "Connect the source" })).toHaveAttribute("href", expect.stringMatching(/\/connect\/from$/));
    expect(page.step()).toBe("review");
  });
});
