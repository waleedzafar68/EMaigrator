import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Results } from "./Results";
import { ApiError } from "../api/client";
import * as api from "../api/migrations";
import type { Results as ResultsData } from "../api/types";
import { aMigration } from "../test/fixtures";

vi.mock("react-router-dom", () => ({ useParams: () => ({ id: "m1" }) }));

const results: ResultsData = {
  status: "Partial",
  counts: { total: 3201, migrated: 3180, skipped: 18, failed: 3 },
  folders: [],
  matched: false,
  checkedAt: "2026-06-05T00:00:00Z",
  failures: [{
    error: { code: "MESSAGE_TOO_LARGE", detail: "graph:413", diagnosis: "The message is too large.", suggestion: "Copy it by hand.", helpUrl: null },
    count: 3,
  }],
  durationSeconds: 754,
  logDeletesAt: "2026-07-05T00:00:00Z",
};
const noAudit = { items: [], nextAfter: null };

describe("Results", () => {
  afterEach(() => vi.restoreAllMocks());

  it("shows the Partial outcome header, the total and the reasons", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue(results);
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    expect(await screen.findByText(/migration complete — partial/i)).toBeInTheDocument();
    expect(screen.getByText(/3,201 messages/i)).toBeInTheDocument();
    expect(screen.getByText("The message is too large.")).toBeInTheDocument();
  });

  it.each([[true, 1], [false, 0], [null, 0]])("ticks the total only when every folder is verified: %s", async (matched, ticks) => {
    vi.spyOn(api, "getResults").mockResolvedValue({ ...results, matched });
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    const total = await screen.findByText(/3,201 messages/i);
    expect(total.querySelectorAll("svg")).toHaveLength(ticks);
  });

  it("uses the API status for the header and shows the real duration", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue({ ...results, status: "Completed", durationSeconds: 754 });
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    // status "Completed" reads as plain complete (no "— Partial" suffix)
    expect(await screen.findByText(/^migration complete$/i)).toBeInTheDocument();
    expect(screen.getByText(/took 12:34/i)).toBeInTheDocument(); // 754s → 12:34
  });

  it("shows an in-progress header and no reconcile button while the job is running", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue({ ...results, status: "Running", failures: [] });
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    expect(await screen.findByText(/run in progress — running/i)).toBeInTheDocument();
    expect(screen.queryByText(/migration complete/i)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /reconcile \/ repair/i })).not.toBeInTheDocument();
    expect(screen.getByText(/already running/i)).toBeInTheDocument();
  });

  it("shows the real log-retention deadline and hides duration when null", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue({ ...results, durationSeconds: null, logDeletesAt: "2026-07-05T00:00:00Z" });
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    await screen.findByText(/migration complete — partial/i);
    expect(screen.getByText(/auto-deletes on/i)).toBeInTheDocument();
    expect(screen.queryByText(/^Took /)).not.toBeInTheDocument();
  });

  it("hides the log-retention line when logDeletesAt is null", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue({ ...results, logDeletesAt: null });
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    await screen.findByText(/migration complete — partial/i);
    expect(screen.queryByText(/auto-deletes/i)).not.toBeInTheDocument();
  });

  it("re-runs unfinished items", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue(results);
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    const rerun = vi.spyOn(api, "rerun").mockResolvedValue(aMigration());
    render(<Results />);
    await screen.findByText(/migration complete — partial/i);
    await userEvent.click(screen.getByRole("button", { name: /re-run unfinished/i }));
    expect(rerun).toHaveBeenCalledWith("m1");
  });

  it("api_new_15_a_failed_rerun_says_why", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue(results);
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    const rerun = vi.spyOn(api, "rerun").mockRejectedValue(new ApiError(409, "This job is Completed."));
    render(<Results />);
    const button = await screen.findByRole("button", { name: /re-run unfinished/i });
    const address = window.location.href;
    await userEvent.click(button);
    expect(await screen.findByRole("alert")).toHaveTextContent("This job is Completed.");
    expect(window.location.href).toBe(address);
    expect(button).toHaveFocus();
    await userEvent.click(button);
    expect(rerun).toHaveBeenCalledTimes(2);
  });

  it("sends one re-run for a double click, and keeps the focus", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue(results);
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    const rerun = vi.spyOn(api, "rerun").mockReturnValue(new Promise(() => {}));
    render(<Results />);
    const button = await screen.findByRole("button", { name: /re-run unfinished/i });
    await userEvent.dblClick(button);
    expect(rerun).toHaveBeenCalledOnce();
    expect(button).toHaveTextContent("Starting…");
    expect(button).toHaveFocus();
  });

  it("renders an error state (not an infinite skeleton) when getResults fails", async () => {
    vi.spyOn(api, "getResults").mockRejectedValue(new ApiError(500, "Results unavailable"));
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    expect(await screen.findByRole("alert")).toHaveTextContent(/results unavailable/i);
    expect(screen.queryByRole("status", { name: /loading results/i })).not.toBeInTheDocument();
  });

  it("reconciles: clicking the action calls reconcile and shows the running state", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue(results);
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    const reconcile = vi.spyOn(api, "reconcile").mockResolvedValue(aMigration({ status: "Running" }));
    render(<Results />);
    await screen.findByText(/migration complete — partial/i);

    await userEvent.click(screen.getByRole("button", { name: /reconcile \/ repair/i }));

    expect(reconcile).toHaveBeenCalledWith("m1");
    expect(await screen.findByText(/reconcile started — now running/i)).toBeInTheDocument();
  });

  it("reconcile failure renders an ErrorAlert (not an infinite skeleton)", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue(results);
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    vi.spyOn(api, "reconcile").mockRejectedValue(new ApiError(500, "Reconcile failed"));
    render(<Results />);
    await screen.findByText(/migration complete — partial/i);

    await userEvent.click(screen.getByRole("button", { name: /reconcile \/ repair/i }));

    expect(await screen.findByRole("alert")).toHaveTextContent(/reconcile failed/i);
  });

  it("offers CSV and PDF export links", async () => {
    vi.spyOn(api, "getResults").mockResolvedValue(results);
    vi.spyOn(api, "getAudit").mockResolvedValue(noAudit);
    render(<Results />);
    await screen.findByText(/migration complete — partial/i);
    expect(screen.getByRole("link", { name: /csv/i })).toHaveAttribute("href", "/api/v1/migrations/m1/report?format=csv");
    expect(screen.getByRole("link", { name: /pdf/i })).toHaveAttribute("href", "/api/v1/migrations/m1/report?format=pdf");
  });
});
