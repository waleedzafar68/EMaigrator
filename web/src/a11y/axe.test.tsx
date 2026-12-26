import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axe } from "vitest-axe";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Migration } from "../api/types";
import { admin, fakeServer, json, open, refusal } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMailbox, aMigration, aProgress } from "../test/fixtures";
import { authFailed, openStep, ready } from "../test/wizard";

describe("axe a11y", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });
  it("dashboard has no detectable violations", async () => {
    const [streams, calls] = [fakeEventSource(), { "GET /auth/me": () => json(200, admin) }];
    const list = "GET /migrations?limit=100";
    const items = (["Running", "AwaitingApproval", "Partial"] as const).map((status, i) => (
      aMigration({ id: `m${3 - i}`, status, ...ready, progress: i ? null : aProgress({ msgPerMin: 5 }) })
    ));
    let answer = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    fakeServer({ ...calls, [list]: () => answer() });
    const { container } = await open("/");
    await screen.findByRole("alert");
    expect(await axe(container), "failed").toHaveNoViolations();
    answer = () => json(200, { items, nextAfter: "m1" });
    await userEvent.click(screen.getByRole("button", { name: "Try again" }));
    await screen.findAllByRole("listitem");
    expect(await axe(container), "cards").toHaveNoViolations();
    await userEvent.click(screen.getByRole("button", { name: "List view" }));
    act(() => streams[0].fail(FakeEventSource.CONNECTING));
    expect(await axe(container), "list, reconnecting").toHaveNoViolations();
    localStorage.clear();
  });

  it.each<[string, Partial<Migration>]>([
    ["running", { status: "Running" }],
    ["paused", { status: "Paused" }],
    ["cancelling", { status: "Running", cancelling: true }],
    ["finished", { status: "Completed" }],
    ["finished with failures", { status: "Partial" }],
    ["check and repair", {
      status: "Running", mode: "reconcile",
      progress: aProgress({ reconcile: { foldersDone: 1, folderTotal: 2, copied: 1, backfilled: 2, skipped: 3 } }),
    }],
  ])("the run page has no detectable violations: %s", async (_, job) => {
    const streams = fakeEventSource();
    const waits = new Date(Date.now() + 60_000).toISOString();
    const { container } = await openStep("run", { ...ready, progress: aProgress({ msgPerMin: 5, throttled: true }), ...job }, {
      "GET /mailboxes": () => json(200, [aMailbox({ throttledUntil: waits }), aMailbox({ id: "b2", source: "b@old.com", status: "Failed", error: authFailed })]),
      "POST /pause": () => refusal(409, "INVALID_STATE", "This is not possible at this point of the migration."),
    });
    await screen.findByRole("table");
    expect(await axe(container)).toHaveNoViolations();
    act(() => streams[0].fail(FakeEventSource.CONNECTING));
    const pause = screen.queryByRole("button", { name: "Pause" });
    if (pause) await userEvent.click(pause);
    expect(await axe(container), "reconnecting").toHaveNoViolations();
  });

  const wrong = (field: string) => () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { [field]: ["No."] });
  const broken = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
  it.each([
    ["/login", "POST /auth/login", "email"],
    ["/register", "POST /auth/register", "password"],
    ["/register#invite=xyz", "POST /auth/register", "email"],
    ["/reset", "POST /auth/reset-request", "email"],
    ["/reset#code=abc", "POST /auth/reset", "password"],
    ["/invite", "POST /auth/invites", "email"],
  ])("%s has no detectable violations, with and without errors", async (address, call, field) => {
    let answer = broken;
    fakeServer({ "GET /auth/me": () => json(200, admin), [call]: () => answer() });
    const { container } = await open(address);
    expect(await axe(container)).toHaveNoViolations();
    for (const input of container.querySelectorAll("input")) await userEvent.type(input, "a@example.com");
    await userEvent.keyboard("{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(await axe(container)).toHaveNoViolations();
    answer = wrong(field);
    await userEvent.click(container.querySelector("[type=submit]")!);
    await waitFor(() => expect(container.querySelector("[aria-invalid=true]")).toHaveFocus());
    expect(await axe(container)).toHaveNoViolations();
  });

  it("an invite link has no detectable violations", async () => {
    const made = { link: "http://localhost:3000/register#invite=xyz", expiresAt: "2027-01-11T09:00:00Z" };
    fakeServer({ "GET /auth/me": () => json(200, admin), "POST /auth/invites": () => json(201, made) });
    const { container } = await open("/invite");
    await userEvent.type(screen.getByLabelText("Email"), "second@example.com{Enter}");
    await userEvent.click(await screen.findByRole("button", { name: "Copy link" }));
    await screen.findByText(/^The link is selected\./);
    expect(await axe(container)).toHaveNoViolations();
  });
});
