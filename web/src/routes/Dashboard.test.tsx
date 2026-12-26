import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Dashboard } from "./Dashboard";
import * as api from "../api/migrations";
import type { Migration } from "../api/types";
import { type FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMigration, aProgress } from "../test/fixtures";

vi.mock("../api/migrations");

const draft = aMigration({ id: "d1", from: "imap", to: "graph", mailboxCount: 1 });
const running = aMigration({
  id: "r1", status: "Running", from: "imap", to: "graph", isBatch: true, mailboxCount: 218,
  progress: aProgress({ total: 218, migrated: 126, percent: 57.7, msgPerMin: 1402 }),
});

let streams: FakeEventSource[];

async function renderDash(...items: Migration[]) {
  vi.mocked(api.listMigrations).mockResolvedValue({ items, nextAfter: null });
  const page = render(<MemoryRouter><Dashboard /></MemoryRouter>);
  if (items.length) await waitFor(() => expect(streams).toHaveLength(1));
  return page;
}

describe("Dashboard", () => {
  beforeEach(() => { streams = fakeEventSource(); });
  afterEach(() => { vi.clearAllMocks(); });

  it("shows the welcome state when there are no migrations", async () => {
    await renderDash();
    expect(await screen.findByRole("button", { name: /start your first migration/i })).toBeInTheDocument();
    expect(streams).toHaveLength(0);
  });

  it("lists migrations with status chips, context actions, and per-row progress", async () => {
    await renderDash(draft, running);
    expect(await screen.findByText("218 mailboxes")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /resume/i })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /view/i })).toBeInTheDocument();
    expect(screen.getByText("58%")).toBeInTheDocument();
  });

  it("toggles cards/list density and persists the choice", async () => {
    await renderDash(running);
    await screen.findByText("218 mailboxes");
    await userEvent.click(screen.getByRole("button", { name: /list view/i }));
    await waitFor(() => expect(localStorage.getItem("em-dash-layout")).toBe("list"));
  });

  it("follows every job over one stream", async () => {
    const other = aMigration({ id: "r2", status: "Paused", mailboxCount: 3, progress: aProgress({ percent: 10 }) });
    const { unmount } = await renderDash(running, other);
    await screen.findByText("218 mailboxes");
    expect(streams.map((stream) => stream.url)).toEqual(["/api/v1/events"]);

    act(() => streams[0].send("snapshot", {
      migrations: [{ id: "r1", status: "Running", mode: "migrate", cancelling: false, progress: aProgress({ percent: 60 }) }],
    }));
    expect(screen.getByText("60%")).toBeInTheDocument();

    act(() => streams[0].send("progress", {
      migrationId: "r1", mode: "migrate", cancelling: false, progress: aProgress({ percent: 100 }), mailbox: null,
    }));
    expect(screen.getByText("100%")).toBeInTheDocument();
    act(() => streams[0].send("status", { migrationId: "r1", status: "Completed" }));
    expect(screen.getByRole("status", { name: /migrated/i })).toBeInTheDocument();
    expect(screen.getByText("10%")).toBeInTheDocument();
    expect(streams).toHaveLength(1);

    unmount();
    expect(streams[0].readyState).toBe(2);
  });

  it("ignores an event of a job that is not in the list", async () => {
    await renderDash(running);
    await screen.findByText("218 mailboxes");
    act(() => streams[0].send("progress", {
      migrationId: "other", mode: "migrate", cancelling: false, progress: aProgress({ percent: 1 }), mailbox: null,
    }));
    expect(screen.getByText("58%")).toBeInTheDocument();
  });
});
