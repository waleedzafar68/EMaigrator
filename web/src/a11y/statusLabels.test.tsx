import { screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { JobStatus } from "../api/types";
import { admin, fakeServer, json, open } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration } from "../test/fixtures";

const WORDS: Record<JobStatus, string> = {
  Draft: "Draft", PreFlight: "Scanning", AwaitingApproval: "Needs your approval", Running: "Copying", Paused: "Paused",
  Completed: "Finished", Partial: "Needs your attention", Failed: "Failed", Cancelled: "Cancelled",
};

describe("status is never color alone", () => {
  afterEach(() => { vi.unstubAllGlobals(); localStorage.clear(); });

  it.each(["cards", "list"])("every job of the dashboard has its status in words: %s", async (layout) => {
    localStorage.setItem("em-dash-layout", layout);
    fakeEventSource();
    const items = Object.keys(WORDS).map((status, i) => aMigration({ id: `m${9 - i}`, status: status as JobStatus }));
    fakeServer({ "GET /auth/me": () => json(200, admin), "GET /migrations?limit=100": () => json(200, { items, nextAfter: null }) });
    await open("/");
    const jobs = await screen.findAllByRole("listitem");
    expect(jobs).toHaveLength(9);
    for (const [i, text] of Object.values(WORDS).entries()) {
      const job = document.getElementById(`open-m${9 - i}`)!.closest("li")!;
      expect(within(job).getByText(text)).toBeInTheDocument();
    }
    // Twenty jobs would talk without end.
    expect(screen.getAllByRole("status")).toHaveLength(1);
  });
});
