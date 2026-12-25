import { act, render, screen, waitFor } from "@testing-library/react";
import { RouterProvider } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "../api/migrations";
import * as providers from "../api/providers";
import type { ConnectionView, Migration } from "../api/types";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration } from "../test/fixtures";
import { router } from "./router";

vi.mock("../api/migrations");
vi.mock("../api/providers");

const never = () => new Promise<never>(() => {});
const id = aMigration().id;

function connection(change?: Partial<ConnectionView>): ConnectionView {
  return {
    provider: "imap", auth: "ImapBasic", settings: {}, hasSecret: true,
    testedAt: "2027-01-04T09:05:00Z", testOk: true, testError: null, ...change,
  };
}

describe("router", () => {
  beforeEach(() => {
    fakeEventSource();
    // The steps ask for more than this test is about.
    vi.mocked(api.startPreflight).mockImplementation(never);
    vi.mocked(api.getResults).mockImplementation(never);
    vi.mocked(api.getAudit).mockImplementation(never);
    vi.mocked(providers.listProviders).mockImplementation(never);
    vi.mocked(api.listMigrations).mockImplementation(never);
  });
  afterEach(() => vi.unstubAllGlobals());

  const both = { from: "imap", to: "graph" } as const;
  const ok = connection();
  const ready = { ...both, connections: { from: ok, to: ok }, mailboxCount: 1 };
  const cases: [Partial<Migration>, string][] = [
    [{ wizardStep: 1 }, "mode"],
    [{ wizardStep: 2 }, "from-to"],
    [both, "connect/from"],
    [{ ...both, connections: { from: connection({ testOk: false }), to: ok } }, "connect/from"],
    [{ ...both, connections: { from: ok, to: null } }, "connect/to"],
    [{ ...ready, connections: { from: connection({ hasSecret: false }), to: ok } }, "connect/from"],
    [{ ...ready, connections: { from: ok, to: connection({ hasSecret: false }) } }, "connect/to"],
    [{ ...ready, mailboxCount: 0 }, "scope"],
    [ready, "review"],
    [{ ...ready, mode: "reconcile" }, "scope"],
    [{ ...ready, status: "PreFlight" }, "review"],
    [{ ...ready, status: "AwaitingApproval" }, "review"],
    [{ ...ready, status: "Running" }, "run"],
    [{ ...ready, status: "Paused" }, "run"],
    [{ ...ready, status: "Completed" }, "results"],
    [{ ...ready, status: "Partial" }, "results"],
    [{ ...ready, status: "Failed" }, "results"],
    [{ ...ready, status: "Cancelled" }, "results"],
  ];

  it("g60_a_job_address_opens_the_right_step", async () => {
    render(<RouterProvider router={router} />);
    for (const [change, step] of cases) {
      vi.mocked(api.getMigration).mockResolvedValue(aMigration(change));
      await act(() => router.navigate("/"));
      await act(() => router.navigate(`/migrations/${id}`));
      const path = `/migrations/${id}/${step}`;
      await waitFor(() => expect(router.state.location.pathname, JSON.stringify(change)).toBe(path));
      // Back leads to where the person came from, not to the address that jumps.
      expect(router.state.historyAction).toBe("REPLACE");
    }
  });

  it("shows a page that breaks as an error, inside the frame of the app", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    vi.mocked(api.getMigration).mockResolvedValue(aMigration({ ...both, connections: null as never }));
    render(<RouterProvider router={router} />);
    await act(() => router.navigate("/"));
    await act(() => router.navigate(`/migrations/${id}`));
    expect(await screen.findByRole("alert")).toHaveTextContent("This page cannot be shown.");
    expect(screen.getByRole("navigation")).toBeInTheDocument();
    log.mockRestore();

    await act(() => router.navigate("/"));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("says that an unknown address has no page", async () => {
    render(<RouterProvider router={router} />);
    await act(() => router.navigate("/nope"));
    expect(await screen.findByRole("alert")).toHaveTextContent("There is no page at this address.");
    expect(screen.getByRole("link", { name: "Go to the dashboard" })).toHaveAttribute("href", "/");
  });
});
