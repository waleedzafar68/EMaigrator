import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { StepReview } from "./StepReview";
import * as api from "../api/migrations";
import type { PreflightIssue, PreflightPlan } from "../api/types";
import { aMigration } from "../test/fixtures";

const nav = vi.fn();
vi.mock("react-router-dom", () => ({ useNavigate: () => nav, useOutletContext: () => ({ migration: { id: "m1" } }) }));

const cleanPlan: PreflightPlan = { scanning: false, scanNo: 2, issues: [], estimate: { mailboxCount: 1, folderCount: 14, messageCount: 3201, totalBytes: 262144000, estimatedDurationSeconds: 720 } };
const issue: PreflightIssue = {
  id: "i1", issueType: "FolderTooDeep", severity: "Warning", mailboxId: "b1", path: ["a", "b", "c", "d", "e"], count: 12,
  recommendedAction: "FlattenFolder", options: ["FlattenFolder", "RenameFolder", "SkipMessage"], description: "12 folders exceed Outlook's depth",
};
const issuePlan: PreflightPlan = {
  scanning: false,
  scanNo: 2,
  issues: [issue, { ...issue, id: "i2", description: "A second folder" }, { ...issue, id: "i3", options: [], description: "Only a note" }],
  estimate: { mailboxCount: 218, folderCount: 900, messageCount: 1200000, totalBytes: 0, estimatedDurationSeconds: 7800 },
};
const blockerPlan: PreflightPlan = { ...issuePlan, issues: [{ ...issue, severity: "Blocker", description: "a blocker that must be fixed" }] };

describe("StepReview", () => {
  beforeEach(() => { vi.spyOn(api, "startPreflight").mockResolvedValue(undefined); });
  afterEach(() => vi.restoreAllMocks());

  it("starts the preflight scan then polls for the plan", async () => {
    vi.spyOn(api, "getPreflight").mockResolvedValue(cleanPlan);
    render(<StepReview />);
    await screen.findByText(/ready to migrate/i);
    expect(api.startPreflight).toHaveBeenCalledWith("m1");
    expect(api.getPreflight).toHaveBeenCalledWith("m1");
  });

  it("shows a clean Ready card when there are no issues", async () => {
    vi.spyOn(api, "getPreflight").mockResolvedValue(cleanPlan);
    render(<StepReview />);
    expect(await screen.findByText(/ready to migrate/i)).toBeInTheDocument();
    expect(screen.getByText(/~12 min/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /start migration/i })).toBeEnabled();
  });

  it("shows the Reviewing state while scanning, then renders the plan once the scan finishes", async () => {
    // First poll: the background scan is still running (scanning:true, empty estimate). Second poll: done.
    const scanningPlan: PreflightPlan = { scanning: true, scanNo: 2, issues: [], estimate: { mailboxCount: 0, folderCount: 0, messageCount: 0, totalBytes: 0, estimatedDurationSeconds: 0 } };
    vi.spyOn(api, "getPreflight")
      .mockResolvedValueOnce(scanningPlan)
      .mockResolvedValue(cleanPlan);
    render(<StepReview />);
    expect(await screen.findByRole("status", { name: /reviewing your mailboxes/i })).toBeInTheDocument();
    // The 1.5s re-poll resolves to the stored plan; the Reviewing state is replaced by the Ready card.
    expect(await screen.findByText(/ready to migrate/i, undefined, { timeout: 3000 })).toBeInTheDocument();
    expect(api.getPreflight).toHaveBeenCalledTimes(2);
  });

  it("surfaces a fetch failure as an error (not an infinite spinner)", async () => {
    vi.spyOn(api, "getPreflight").mockRejectedValue(new Error("preflight unavailable"));
    render(<StepReview />);
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(screen.queryByRole("status", { name: /reviewing your mailboxes/i })).not.toBeInTheDocument();
  });

  it("shows bulk resolution dropdowns and keeps Start enabled for non-blocking issues", async () => {
    vi.spyOn(api, "getPreflight").mockResolvedValue(issuePlan);
    render(<StepReview />);
    expect(await screen.findByText(/exceed outlook's depth/i)).toBeInTheDocument();
    // An issue without options has nothing to choose.
    expect(screen.getAllByRole("combobox", { name: /resolution for foldertoodeep/i })).toHaveLength(2);
    expect(screen.getByRole("button", { name: /approve plan & start/i })).toBeEnabled();
  });

  it("blocks Start when a Blocker-severity issue is present", async () => {
    vi.spyOn(api, "getPreflight").mockResolvedValue(blockerPlan);
    render(<StepReview />);
    expect(await screen.findByText(/a blocker that must be fixed/i)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /approve plan & start/i })).toBeDisabled();
  });

  it("approves with the chosen resolutions", async () => {
    vi.spyOn(api, "getPreflight").mockResolvedValue(issuePlan);
    const approve = vi.spyOn(api, "approve").mockResolvedValue(aMigration());
    render(<StepReview />);
    await screen.findByText(/exceed outlook's depth/i);
    await userEvent.selectOptions(screen.getAllByRole("combobox")[1], "SkipMessage");
    await userEvent.click(screen.getByRole("button", { name: /approve plan & start/i }));
    await waitFor(() => expect(approve).toHaveBeenCalledWith("m1", {
      scanNo: 2,
      resolutions: [{ issueId: "i1", action: "FlattenFolder" }, { issueId: "i2", action: "SkipMessage" }],
    }));
    expect(nav).toHaveBeenCalledWith("/migrations/m1/run");
  });
});
