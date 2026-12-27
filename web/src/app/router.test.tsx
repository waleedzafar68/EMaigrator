import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import * as auth from "../api/auth";
import { ApiError, apiFetch } from "../api/client";
import * as api from "../api/migrations";
import * as providers from "../api/providers";
import type { ConnectionView, Migration } from "../api/types";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration } from "../test/fixtures";
import { router } from "./router";

vi.mock("../api/auth");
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
    // The frame and the steps ask for more than this test is about.
    vi.mocked(auth.getMe).mockImplementation(never);
    vi.mocked(api.startPreflight).mockImplementation(never);
    vi.mocked(api.getResults).mockImplementation(never);
    vi.mocked(api.getAudit).mockImplementation(never);
    vi.mocked(providers.listProviders).mockImplementation(never);
    vi.mocked(api.listMigrations).mockImplementation(never);
  });

  const both = { from: "imap", to: "graph" } as const;
  const ok = connection();
  const ready = { ...both, connections: { from: ok, to: ok }, mailboxCount: 1 };
  const cases: [Partial<Migration>, string][] = [
    [{ wizardStep: 1 }, "mode"],
    [{ wizardStep: 2 }, "from-to"],
    [{ from: "imap", wizardStep: 2 }, "from-to"],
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
    [{ ...ready, status: "Cancelled", startedAt: "2027-01-04T09:10:00Z" }, "results"],
    [{ ...ready, status: "Cancelled" }, "run"], // it never ran, so it has no results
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

  describe("with an old job still on the page", () => {
    const other = "0193e7a0-0000-7000-8000-000000000002";
    let answer: (m: Migration) => void;
    /** On a step of a draft. Every answer from now on waits for `answer`. */
    async function onAStep() {
      vi.mocked(api.getMigration).mockResolvedValue(aMigration());
      render(<RouterProvider router={router} />);
      await act(() => router.navigate(`/migrations/${id}/mode`));
      await screen.findByRole("button", { name: "Discard this migration" });
      vi.mocked(api.getMigration).mockImplementation(() => new Promise((resolve) => { answer = resolve; }));
    }

    it.each([
      ["another job", other, "Completed", "results"],
      ["the same job, which runs now", id, "Running", "run"],
    ] as const)("waits for the answer before it chooses a step: %s", async (_, next, status, step) => {
      await onAStep();
      await act(() => router.navigate(`/migrations/${next}`));
      expect(router.state.location.pathname).toBe(`/migrations/${next}`);
      expect(screen.getByRole("status", { name: "Loading" })).toBeInTheDocument();
      await act(async () => answer(aMigration({ ...ready, id: next, status })));
      expect(router.state.location.pathname).toBe(`/migrations/${next}/${step}`);
    });

    it("asks anew at each visit, also at the same address", async () => {
      await onAStep();
      await act(() => router.navigate(`/migrations/${id}`));
      await act(async () => answer(aMigration()));
      expect(router.state.location.pathname).toBe(`/migrations/${id}/mode`);
      // Back at the first address before the step has its answer.
      await act(() => router.navigate(`/migrations/${id}`));
      expect(router.state.location.pathname).toBe(`/migrations/${id}`);
      await act(async () => answer(aMigration({ ...ready, status: "Running" })));
      expect(router.state.location.pathname).toBe(`/migrations/${id}/run`);

      vi.mocked(api.getMigration).mockClear();
      await act(() => router.navigate(`/migrations/${id}/run`));
      expect(api.getMigration).toHaveBeenCalledOnce();
    });

    it("shows the job again when a read works after one that failed", async () => {
      await onAStep();
      vi.mocked(api.getMigration).mockRejectedValueOnce(new ApiError(0, "The server cannot be reached."));
      await act(() => router.navigate(`/migrations/${id}/review`));
      expect(await screen.findByRole("alert")).toHaveTextContent("The server cannot be reached.");
      await act(() => router.navigate(-1));
      await waitFor(() => expect(router.state.location.pathname).toBe(`/migrations/${id}/mode`));
      // Until the answer is there: no jump to the old job and back.
      expect(screen.getByRole("alert")).toBeInTheDocument();
      await act(async () => answer(aMigration()));
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Discard this migration" })).toBeInTheDocument();
    });

    it("never shows it at the address of another job, nor its half confirmed discard", async () => {
      await onAStep();
      await userEvent.click(screen.getByRole("button", { name: "Discard this migration" }));
      await act(() => router.navigate(`/migrations/${other}/mode`));
      expect(screen.queryByRole("button", { name: /discard/i })).not.toBeInTheDocument();
      await act(async () => answer(aMigration({ id: other })));
      expect(screen.getByRole("button", { name: "Discard this migration" })).toBeInTheDocument();
    });
  });

  it.each(["/login", "/register", "/reset", "/register/"])("leads to sign-in after a 401, and leaves a person alone at %s", async (address) => {
    vi.stubGlobal("fetch", () => Promise.resolve(new Response("{}", { status: 401 })));
    render(<RouterProvider router={router} />);
    await act(() => router.navigate("/"));
    await act(() => expect(apiFetch("/x")).rejects.toMatchObject({ status: 401 }));
    expect(router.state.location.pathname).toBe("/login");
    // Back must not lead to the page that needs a session, which would lead here again.
    expect(router.state.historyAction).toBe("REPLACE");
    await act(() => router.navigate(address));
    const { key } = router.state.location;
    await act(() => expect(apiFetch("/x")).rejects.toMatchObject({ status: 401 }));
    expect(router.state.location).toMatchObject({ pathname: address, key });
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

  it("g68_an_unknown_address_shows_a_page", async () => {
    render(<RouterProvider router={router} />);
    for (const address of ["/nope", `/migrations/${id}/nope`, `/migrations/${id}/connect/nope`]) {
      await act(() => router.navigate(address));
      expect(await screen.findByRole("heading", { name: "Page not found" })).toBeInTheDocument();
      expect(screen.getByRole("link", { name: "Go to your migrations" })).toHaveAttribute("href", "/");
      expect(document.title).toBe("Page not found - EMaigrator");
    }

    vi.mocked(api.getMigration).mockRejectedValue(new ApiError(404, "There is nothing at this address.", { code: "NOT_FOUND" }));
    await act(() => router.navigate(`/migrations/${id}/run`));
    expect(await screen.findByRole("alert")).toHaveTextContent("This migration does not exist or belongs to someone else.");
    expect(screen.getByRole("link", { name: "Go to your migrations" })).toHaveAttribute("href", "/");
  });
});
