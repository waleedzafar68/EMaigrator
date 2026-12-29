import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MailboxProgress, Migration, Results } from "../api/types";
import { json } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMailbox, someResults } from "../test/fixtures";
import { openStep, ready } from "../test/wizard";

const START = "2027-01-01T09:00:00Z";
const ended: Partial<Migration> = {
  ...ready, mode: "migrate", status: "Completed", startedAt: START, finishedAt: "2027-01-01T09:12:34Z", keepSecretsUntil: "2027-01-10T23:59:59Z",
};
const { from, to } = ready.connections!;
const noSecret = { from: { ...from!, hasSecret: false }, to: { ...to!, hasSecret: false } };

async function open(job: Partial<Migration> = {}, results: Partial<Results> = {}, boxes = [aMailbox({ status: "Completed", startedAt: START })]) {
  fakeEventSource();
  const start = (save: (change: Partial<Migration>) => Response) => save({ status: "Running", finishedAt: null });
  const page = await openStep("results", { ...ended, ...job }, {
    "GET /mailboxes": () => json(200, boxes),
    "GET /results": () => json(200, someResults(results)),
    "GET /audit": () => json(200, { items: [], nextAfter: null }),
    "POST /rerun": start,
    "POST /reconcile": start,
  });
  await screen.findByRole("heading", { name: /^(Run it again|What to do next)$/ });
  return page;
}

const card = () => screen.getByRole("region", { name: /^How to switch to the new mailbox(es)?$/ });
const steps = () => within(within(card()).getAllByRole("list").find(({ tagName }) => tagName === "OL")!).getAllByRole("listitem").map(({ textContent }) => textContent);
const points = () => within(card()).getAllByRole("list").filter(({ tagName }) => tagName === "UL").flatMap((list) => within(list).getAllByRole("listitem")).map(({ textContent }) => textContent);
const button = (name: string) => screen.queryByRole("button", { name });

describe("SecondPass", () => {
  beforeEach(() => { vi.useFakeTimers({ now: new Date("2027-01-01T10:00:00Z"), toFake: ["Date"] }); });
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  it("f4_card_names_the_steps_and_the_limits", async () => {
    for (const status of ["Completed", "Partial"] as const) {
      const { sent, step } = await open({ status }, { matched: status === "Completed" || null });
      expect(card()).toHaveTextContent("New mail goes to the old mailbox until your domain points to the new provider. A second pass is one more run: it copies the mail that has arrived since.");
      expect(steps()).toEqual([
        "Some days before the switch, open the DNS settings of your domain at the company that manages it. Find the MX record: it says where new mail goes. Set its TTL to 3,600 seconds or less. The TTL says how long other mail servers remember the old record.",
        "Run the migration once. You have done this. The passwords are deleted by themselves on 10 January 2027. After that, a second pass asks for them again.",
        "In Microsoft 365, create every alias, group and shared mailbox. After the switch, mail to an address that does not exist there is refused.",
        "Change the MX record to the value that Microsoft 365 gives you for your domain. New mail now starts to arrive in the new mailbox.",
        "From now on, work only in the new mailbox. Wait at least 72 hours. Then check that no new mail arrives in the old mailbox any more.",
        "Press “Run a second pass”. Repeat it until the page shows 0 under Copied. If Failed is not 0 then, do what Why messages failed says. Messages that people deleted on purpose in the new mailbox show as missing. That is all right.",
        "Do what the top of this page says. Save the contacts, calendars and mail rules of the old mailbox: only mail was copied. Only then delete the old mailbox.",
      ]);
      expect(points()).toEqual([
        "It does not repeat what you do in the old mailbox after the first run, such as reading or deleting a message.",
        "If you move a message to another folder in the old mailbox, it is copied again into that folder.",
        "If you delete a message for good in the new mailbox, it is not copied again. While it is still in the old mailbox, it shows as missing, and Check and repair brings it back.",
      ]);
      expect(card()).not.toHaveTextContent(/\ba pass\b|another run/); // one word for one thing
      expect(button("Run again")).toBeNull(); // the same call, twice on one page
      expect(button("Check and repair")).toBeInTheDocument();
      await userEvent.click(within(card()).getByRole("button", { name: "Run a second pass" }));
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([["POST /rerun", undefined]]);
      cleanup();
    }
  });

  it("does not promise passwords that nobody keeps", async () => {
    const ways = [
      [null, "The second pass asks for the passwords again, because no day was chosen until which to keep them."],
      ["2026-12-31T23:59:59Z", "The second pass asks for the passwords again, because the day until which they were kept is over."],
      // One can be gone before its day.
      ["2027-01-10T23:59:59Z", "A second pass asks for each password that is gone. The others are deleted by themselves on 10 January 2027."],
    ] as const;
    for (const [keepSecretsUntil, text] of ways) {
      const { sent } = await open({ keepSecretsUntil, connections: noSecret });
      expect(steps()[1]).toBe(`Run the migration once. You have done this. ${text}`);
      await userEvent.click(button("Run a second pass")!);
      expect(within(card()).getByLabelText("Password for alice@example.com")).toBeInTheDocument();
      expect(within(card()).getByLabelText("Client secret of the Microsoft 365 app")).toBeInTheDocument();
      expect(sent()).toEqual([]);
      cleanup();
    }
  });

  it("does not promise the password of one mailbox of a batch when only that one is gone", async () => {
    for (const [hasSecret, text] of [
      [true, "The passwords are deleted by themselves on 10 January 2027. After that, a second pass asks for them again."],
      [false, "A second pass asks for each password that is gone. The others are deleted by themselves on 10 January 2027."],
    ] as const) {
      // The first one is that of the connection, which has the password.
      const boxes = ["alice", "b"].map((user, i) => aMailbox({ id: user, source: `${user}@example.com`, dest: `${user}@example.org`, status: "Completed", hasSecret: i > 0 && hasSecret }));
      await open({ isBatch: true, mailboxCount: 2 }, {}, boxes);
      expect(steps()[1]).toBe(`Run the migration once. You have done this. ${text}`);
      cleanup();
    }
  });

  it("does not call the first run done while a mailbox did not end well", async () => {
    const KEPT = "The passwords are deleted by themselves on 10 January 2027. After that, a second pass asks for them again.";
    const of = (...states: MailboxProgress["status"][]) => states.map((status, i) => aMailbox({ id: `m${i}`, source: `m${i}@example.com`, dest: `m${i}@example.org`, status, hasSecret: true }));
    const batch = { isBatch: true, mailboxCount: 2 };
    for (const [job, boxes, text] of [
      [{}, of("Failed"), "This is not done yet: use “Run a second pass” before you go on."],
      [batch, of("Completed", "Cancelled"), "This is not done for every mailbox yet: use “Run a second pass” for it before you go on."],
      [batch, of("Completed", "Partial"), "You have done this."],
    ] as const) {
      await open({ ...job, status: "Partial" }, { matched: null }, boxes);
      expect(steps()[1]).toBe(`Run the migration once. ${text} ${KEPT}`);
      cleanup();
    }
  });

  it("says that new mail is left out when the migration has an end date", async () => {
    await open({ before: "2026-07-01T00:00:00Z" });
    const NOTE = "This migration copies only mail from before 1 July 2026. A second pass does not copy newer mail.";
    expect(within(card()).getByText(NOTE)).toBeInTheDocument();
    expect(points()[0]).toBe("It does not copy mail from 1 July 2026 on.");
    expect(card()).not.toHaveTextContent("that has arrived since");
    // The last steps would else be over before the newest mail is copied.
    expect(steps().slice(5)).toEqual([
      "Do not use “Run a second pass” for the new mail. Start a new migration for the same mailbox and leave Only mail before empty. Mail that is already there is found and not copied twice. Then go on with the results page of that migration.",
      "Do what the top of that page says. Save the contacts, calendars and mail rules of the old mailbox: only mail was copied. Only then delete the old mailbox.",
    ]);
    expect(within(card()).getByRole("link", { name: "Start a new migration" })).toHaveAttribute("href", "/migrations/new");
    cleanup();
    // A day that is still to come: until then a second pass copies all new mail.
    await open({ before: "2027-03-01T00:00:00Z" });
    expect(card()).toHaveTextContent("This migration copies only mail from before 1 March 2027. A second pass does not copy newer mail. Start a new migration for that mail.");
    expect(steps()[5]).toMatch(/^Press “Run a second pass”/);
    cleanup();
    // Also when nobody knows whether the first pass was complete.
    await open({ status: "Partial", before: "2026-07-01T00:00:00Z" }, { matched: null });
    expect(button("Run a second pass")).toHaveAccessibleDescription(/^Recommended now\. A second pass copies the mail from before 1 July 2026 .* once more\.$/);
  });

  it("has its button above the steps when it is recommended now, and else below them", async () => {
    const isAbove = () => Boolean(button("Run a second pass")!.compareDocumentPosition(within(card()).getAllByRole("list")[0]!) & Node.DOCUMENT_POSITION_FOLLOWING);
    await open({ status: "Partial" }, { matched: null });
    expect(isAbove()).toBe(true);
    expect(button("Run a second pass")).toHaveAccessibleDescription("Recommended now, and again in step 6. A second pass copies the mail that was not copied yet and tries failed messages once more.");
    cleanup();
    await open();
    expect(isAbove()).toBe(false);
    expect(button("Run a second pass")).toHaveAccessibleDescription("A second pass copies new mail and tries failed messages once more.");
  });

  it("speaks of every mailbox and of the provider that it is", async () => {
    await open({ isBatch: true, mailboxCount: 2, to: "gmail" });
    expect(screen.getByRole("heading", { name: "How to switch to the new mailboxes" })).toBeInTheDocument();
    expect(steps()[2]).toMatch(/^At the new provider, create/);
    expect(steps()[3]).toBe("Change the MX record to the value that the new provider gives you for your domain. New mail now starts to arrive in the new mailboxes.");
    expect(steps()[6]).toBe("Do what the top of this page says. Save the contacts, calendars and mail rules of the old mailboxes: only mail was copied. Only then delete the old mailboxes.");
  });

  it("stands only after a copy that has ended", async () => {
    for (const job of [{ mode: "reconcile" }, { mode: "reconcile", status: "Partial" }, { status: "Failed" }, { status: "Cancelled" }] as Partial<Migration>[]) {
      const { sent, step } = await open(job, { matched: job.status ? null : true });
      expect(screen.queryByRole("region", { name: /^How to switch/ }), JSON.stringify(job)).toBeNull();
      expect(button("Run a second pass")).toBeNull();
      await userEvent.click(button("Run again")!);
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([["POST /rerun", undefined]]);
      cleanup();
    }
  });
});
