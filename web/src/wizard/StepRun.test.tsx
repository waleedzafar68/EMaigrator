import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { StepRun } from "./StepRun";
import * as api from "../api/migrations";
import type { MailboxProgress, Migration, MigrationMode, Progress } from "../api/types";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMigration, aProgress } from "../test/fixtures";

let outlet: { migration: Migration };
vi.mock("react-router-dom", () => ({
  useOutletContext: () => outlet,
  Link: ({ to, children }: { to: string; children: React.ReactNode }) => <a href={String(to)}>{children}</a>,
}));

let streams: FakeEventSource[];

function show(change?: Partial<Migration>) {
  outlet = { migration: aMigration({ id: "m1", status: "Running", ...change }) };
  return render(<StepRun />);
}

const inFolder = (...currentFolder: string[]): MailboxProgress => ({
  id: "b1", source: "a@old.example.com", dest: "a@new.example.com", status: "Running", currentFolder,
  total: 1, migrated: 0, skipped: 0, failed: 0, msgPerMin: 0, throttledUntil: null,
  startedAt: null, finishedAt: null, error: null,
});

function sendProgress(mode: MigrationMode, progress: Progress, mailbox: MailboxProgress | null = null) {
  act(() => streams[0].send("progress", { migrationId: "m1", mode, cancelling: false, progress, mailbox }));
}

const reconciling = aProgress({
  total: 3158, migrated: 318, skipped: 2840,
  reconcile: { foldersDone: 3, folderTotal: 650, copied: 318, backfilled: 12, skipped: 2840 },
});

describe("StepRun", () => {
  beforeEach(() => {
    sessionStorage.clear();
    streams = fakeEventSource();
  });
  afterEach(() => { vi.restoreAllMocks(); });

  it("renders live progress with current folder and throughput", () => {
    show();
    expect(streams.map((stream) => stream.url)).toEqual(["/api/v1/events?migrationId=m1"]);
    sendProgress("migrate", aProgress({ total: 3201, migrated: 2310, percent: 72.1, msgPerMin: 412 }), inFolder("Archive", "2023"));
    expect(screen.getByText("2,310 / 3,201")).toBeInTheDocument();
    expect(screen.getByText("72%")).toBeInTheDocument();
    expect(screen.getByText("Archive/2023")).toBeInTheDocument();
    expect(screen.getByText("412 msg/min")).toBeInTheDocument();
    expect(screen.getByText(/safe to close/i)).toBeInTheDocument();
  });

  it("shows a throttling chip when the throttled flag is set", () => {
    show();
    sendProgress("migrate", aProgress({ throttled: true }));
    expect(screen.getByText(/slowing to respect limits/i)).toBeInTheDocument();
  });

  it("shows a reconnecting indicator until the next snapshot", () => {
    show();
    act(() => streams[0].fail(FakeEventSource.CONNECTING));
    expect(screen.getByText(/reconnecting/i)).toBeInTheDocument();
    act(() => streams[0].send("snapshot", {
      migrations: [{ id: "m1", status: "Running", mode: "migrate", cancelling: false, progress: aProgress({ total: 20, migrated: 12 }) }],
    }));
    expect(screen.queryByText(/reconnecting/i)).not.toBeInTheDocument();
    expect(screen.getByText("12 / 20")).toBeInTheDocument();
  });

  it("wires pause/resume/cancel controls", async () => {
    const pause = vi.spyOn(api, "pause").mockResolvedValue(aMigration());
    show();
    await userEvent.click(screen.getByRole("button", { name: /pause/i }));
    expect(pause).toHaveBeenCalledWith("m1");
  });

  it("shows Resume (not Pause) when paused", () => {
    show();
    act(() => streams[0].send("status", { migrationId: "m1", status: "Paused" }));
    expect(screen.getByRole("button", { name: /resume/i })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /pause/i })).not.toBeInTheDocument();
  });

  it("takes the status from the snapshot", () => {
    show();
    act(() => streams[0].send("snapshot", {
      migrations: [{ id: "m1", status: "Paused", mode: "migrate", cancelling: false, progress: aProgress() }],
    }));
    expect(screen.getByRole("button", { name: /resume/i })).toBeInTheDocument();
  });

  it("keeps its stream when the same job arrives anew", () => {
    const { rerender } = show();
    outlet = { migration: { ...outlet.migration } };
    rerender(<StepRun />);
    expect(streams).toHaveLength(1);
  });

  it("closes its stream when the person leaves", () => {
    show().unmount();
    expect(streams[0].readyState).toBe(FakeEventSource.CLOSED);
  });

  it("renders folder-based reconcile progress + tiles, not the migrate %-block", () => {
    show({ mode: "reconcile" });
    sendProgress("reconcile", reconciling, inFolder("Inbox"));
    expect(screen.getByText(/folder 3 of/i)).toBeInTheDocument();
    expect(screen.getByText("318")).toBeInTheDocument();        // Copied
    expect(screen.getByText("12")).toBeInTheDocument();         // Attachments backfilled
    expect(screen.getByText(/2,840/)).toBeInTheDocument();      // Already-complete skipped
    // The migrate message-count ratio block must NOT render in reconcile mode.
    expect(screen.queryByText("318 / 3,158")).not.toBeInTheDocument();
  });

  it("reconcile mode without progress shows the Reconciling frame, not the migrate % view", () => {
    show({ mode: "reconcile" });
    expect(screen.getByRole("heading", { name: /reconciling/i })).toBeInTheDocument();
    expect(screen.getByText(/scanning folders/i)).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: /migrating/i })).not.toBeInTheDocument();
  });

  it("keeps reconcile progress and activity over a reload", () => {
    const { unmount } = show({ mode: "reconcile" });
    sendProgress("reconcile", reconciling, inFolder("Sent"));
    unmount();
    show({ mode: "reconcile" });
    expect(screen.getByText(/folder 3 of/i)).toBeInTheDocument();
    expect(screen.getByText("Sent")).toBeInTheDocument(); // activity feed restored
  });

  it("reconcile shows a completion banner with a results link when the run finishes", () => {
    show({ mode: "reconcile" });
    act(() => streams[0].send("status", { migrationId: "m1", status: "Partial" }));
    expect(screen.getByText(/reconcile finished/i)).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /view results/i })).toHaveAttribute("href", "/migrations/m1/results");
    expect(screen.queryByRole("button", { name: /pause/i })).not.toBeInTheDocument();
  });

  it("reconcile shows the terminal banner on a cold load (REST status, no stream)", () => {
    show({ mode: "reconcile", status: "Completed" });
    expect(screen.getByText(/reconcile complete/i)).toBeInTheDocument();
    expect(screen.queryByText(/scanning folders/i)).not.toBeInTheDocument();
  });
});
