import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Migration, Results } from "../api/types";
import { json } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMailbox, anExplained, someResults } from "../test/fixtures";
import { openStep, ready } from "../test/wizard";

const START = "2027-01-01T09:00:00Z";
const ended: Partial<Migration> = {
  ...ready, mode: "migrate", status: "Completed", startedAt: START, finishedAt: "2027-01-01T09:12:34Z", keepSecretsUntil: "2027-01-10T23:59:59Z",
};
const { from, to } = ready.connections!;
const noSecret = { from: { ...from!, hasSecret: false }, to: { ...to!, hasSecret: false } };

async function open(job: Partial<Migration> = {}, results: Partial<Results> = {}) {
  fakeEventSource();
  const start = (save: (change: Partial<Migration>) => Response) => save({ status: "Running", finishedAt: null });
  const page = await openStep("results", { ...ended, ...job }, {
    "GET /mailboxes": () => json(200, [aMailbox({ status: "Completed", startedAt: START })]),
    "GET /results": () => json(200, someResults(results)),
    "GET /audit": () => json(200, { items: [], nextAfter: null }),
    "POST /rerun": start,
    "POST /reconcile": start,
  });
  await screen.findByRole("heading", { name: "Run it again" });
  return page;
}

const card = () => screen.getByRole("region", { name: /^Before you switch to the new mailbox(es)?$/ });
const steps = () => within(card()).getAllByRole("listitem").map(({ textContent }) => textContent);
const button = (name: string) => screen.queryByRole("button", { name });

describe("SecondPass", () => {
  beforeEach(() => { vi.useFakeTimers({ now: new Date("2027-01-01T10:00:00Z"), toFake: ["Date"] }); });
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  it("f4_card_names_the_steps_and_the_limits", async () => {
    for (const status of ["Completed", "Partial"] as const) {
      const { sent, step } = await open({ status }, { matched: status === "Completed" || null });
      expect(steps()).toEqual([
        "Some days before the switch, lower the TTL of the MX record to 3,600 seconds or less. The MX record of your domain says where new mail goes.",
        "Run the migration once. You have done this. The passwords may stay until 10 January 2027. Until then, a pass asks only for one that is gone or was refused.",
        "Create every alias, group and shared mailbox in Microsoft 365. Then change the MX record. New mail now starts to arrive there, and mail to an address that does not exist is refused.",
        "From now on, work only in the new mailbox. Wait at least 72 hours, and until no new mail arrives in the old mailbox.",
        "Press “Run a second pass”. Repeat it until it copies 0 messages and none failed.",
        "The passwords are deleted by themselves on 10 January 2027.",
      ]);
      expect(card()).toHaveTextContent("A second pass copies it.");
      expect(card()).toHaveTextContent(/A second pass copies new messages\. It does not carry over that a message was read, moved or deleted in the old mailbox after the first pass\./);
      expect(card()).toHaveTextContent("A message that you moved to another folder in the old mailbox is copied again into that folder.");
      expect(card()).toHaveTextContent("A message that you deleted for good in the new mailbox is not copied again. It counts as missing, and Check and repair brings it back.");
      expect(button("Run again")).toBeNull(); // the same call, twice on one page
      expect(button("Check and repair")).toBeInTheDocument();
      await userEvent.click(within(card()).getByRole("button", { name: "Run a second pass" }));
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([["POST /rerun", undefined]]);
      cleanup();
    }
  });

  it("does not promise passwords that nobody keeps", async () => {
    for (const keepSecretsUntil of [null, "2026-12-31T23:59:59Z"]) {
      const { sent } = await open({ keepSecretsUntil, connections: noSecret });
      expect(steps()[1]).toMatch(/so they are deleted when a pass ends, and the next pass asks for them again\.$/);
      expect(steps()[5]).toBe("The passwords are deleted by themselves when a pass ends.");
      await userEvent.click(button("Run a second pass")!);
      expect(within(card()).getByLabelText("Password for alice@example.com")).toBeInTheDocument();
      expect(within(card()).getByLabelText("Client secret of the Microsoft 365 app")).toBeInTheDocument();
      expect(sent()).toEqual([]);
      cleanup();
    }
  });

  it("says that new mail is left out when the migration has an end date", async () => {
    await open({ before: "2026-07-01T00:00:00Z" });
    expect(card()).toHaveTextContent("A second pass leaves out mail from 1 July 2026 on. Start a new migration for that mail.");
    expect(card()).toHaveTextContent("A second pass copies new messages from before 1 July 2026.");
    expect(card()).not.toHaveTextContent("A second pass copies it.");
    cleanup();
    // Also when nobody knows whether the first pass was complete.
    await open({ status: "Partial", before: "2026-07-01T00:00:00Z" }, { matched: null });
    expect(button("Run a second pass")).toHaveAccessibleDescription(/Mail from 1 July 2026 on is outside this migration\.$/);
  });

  it("does not wait for the end of failures that only a person can end", async () => {
    const large = anExplained({ code: "GRAPH_MESSAGE_TOO_LARGE", detail: "graph:413" });
    await open({ status: "Partial" }, { matched: false, counts: { total: 2, migrated: 1, skipped: 0, failed: 1 }, failures: [{ error: large, count: 1 }] });
    expect(steps()[4]).toBe("Press “Run a second pass”. Repeat it until it copies 0 messages and no others failed than those named above.");
  });

  it("stands only after a copy that has ended", async () => {
    for (const job of [{ mode: "reconcile" }, { mode: "reconcile", status: "Partial" }, { status: "Failed" }, { status: "Cancelled" }] as Partial<Migration>[]) {
      const { sent, step } = await open(job, { matched: job.status ? null : true });
      expect(screen.queryByRole("region", { name: /^Before you switch/ }), JSON.stringify(job)).toBeNull();
      expect(button("Run a second pass")).toBeNull();
      await userEvent.click(button("Run again")!);
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([["POST /rerun", undefined]]);
      cleanup();
    }
  });
});
