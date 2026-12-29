import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axe } from "vitest-axe";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Migration } from "../api/types";
import { admin, fakeServer, json, open, refusal } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aFolder, aMailbox, aMigration, anExplained, aProgress, someResults } from "../test/fixtures";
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

  it("the results page has no detectable violations, also with its password fields", async () => {
    fakeEventSource();
    const error = anExplained({ helpUrl: "https://emaigrator.com/docs/errors/" });
    const gone = { from: { ...ready.connections!.from!, hasSecret: false }, to: { ...ready.connections!.to!, hasSecret: false } };
    const entry = { mailboxId: "b1", subject: null, messageId: "m@x", date: null, sourceFolder: ["A"], destFolder: ["B"], sizeBytes: 1 };
    const { container } = await openStep("results", { ...ready, status: "Partial", startedAt: "2026-12-27T10:00:00Z", connections: gone }, {
      "GET /mailboxes": () => json(200, [aMailbox({ status: "Partial", error })]),
      "GET /results": () => json(200, someResults({
        matched: false, failures: [{ error, count: 2 }],
        folders: [aFolder({ destMissing: 1 }), aFolder({ source: ["Team"], sourceCount: null, destFound: null, destMissing: null, error })],
      })),
      "GET /audit": () => json(200, { items: [{ ...entry, id: "1", status: "Failed", error }, { ...entry, id: "2", status: "Migrated", error: null }], nextAfter: "2" }),
    });
    await screen.findByRole("button", { name: "Load more" });
    for (const name of ["Run a second pass", "Check and repair"]) await userEvent.click(screen.getByRole("button", { name }));
    expect(container.querySelectorAll("input[type=password]")).toHaveLength(4);
    expect(await axe(container)).toHaveNoViolations();
  });

  const wrong = (field: string) => () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { [field]: ["No."] });
  const broken = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
  it.each([
    ["/login", "POST /auth/login", "email"],
    ["/register", "POST /auth/register", "password"],
    ["/register#invite=xyz", "POST /auth/register", "email"],
    ["/reset", "POST /auth/reset-request", "email"],
    ["/reset#code=abc", "POST /auth/reset", "password"],
    ["/people", "POST /auth/invites", "email"],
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
    const { container } = await open("/people");
    await userEvent.type(screen.getByLabelText("Email"), "second@example.com{Enter}");
    await userEvent.click(await screen.findByRole("button", { name: "Copy link" }));
    await screen.findByText(/^The link is selected\./);
    expect(await axe(container)).toHaveNoViolations();
  });

  it.each(["light", "dark"])("the page of the people has no detectable violations: %s", async (theme) => {
    document.documentElement.dataset.theme = theme;
    const people = [["u1", true], ["u2", false], ["u3", true]].map(([id, isAdmin]) => ({ id, email: `${id}@example.com`, isAdmin, createdAt: "2027-01-04T09:00:00Z" }));
    fakeServer({ "GET /auth/me": () => json(200, admin), "GET /people": () => json(200, { people }), "DELETE /people/u2": broken });
    const { container } = await open("/people");
    await screen.findAllByRole("listitem");
    expect(await axe(container), "list").toHaveNoViolations();
    await userEvent.click(screen.getByRole("button", { name: "Remove u2@example.com" }));
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    await screen.findByRole("alert");
    expect(await axe(container), "question and refusal").toHaveNoViolations();
    delete document.documentElement.dataset.theme;
  });
});
