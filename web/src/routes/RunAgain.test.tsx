import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectionView, Migration } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { HELP } from "../lib/help";
import { aMailbox, someResults } from "../test/fixtures";
import { m365, openStep, ready, workmail } from "../test/wizard";

const START = "2026-12-27T10:00:00Z";
const ended: Partial<Migration> = { ...ready, status: "Partial", startedAt: START, finishedAt: "2026-12-27T10:12:34Z" };
const gone = { hasSecret: false };
const from: ConnectionView = { ...workmail, ...gone };
const to: ConnectionView = { ...m365, ...gone };
const deleted: Partial<Migration> = { ...ended, connections: { from, to } };
const SOURCE = "Password for alice@example.com";
const DEST = "Client secret of the Microsoft 365 app";
const bodyOf = ({ auth, settings }: ConnectionView, secret: string) => ({ auth, settings, secret });

type Answers = Parameters<typeof openStep>[2];

/** The results page, where the component stands. The server keeps a secret that it takes. */
async function openEnded(job: Partial<Migration>, answers: Answers = {}) {
  fakeEventSource();
  const connections = { ...job.connections! };
  const take = (side: "from" | "to") => (save: (change: Partial<Migration>) => Response) => {
    connections[side] = { ...connections[side]!, hasSecret: true };
    return save({ connections: { ...connections } });
  };
  const start = (save: (change: Partial<Migration>) => Response) => save({ status: "Running", finishedAt: null });
  const page = await openStep("results", job, {
    "GET /mailboxes": () => json(200, [aMailbox({ status: "Partial", startedAt: START })]),
    "GET /results": () => json(200, someResults({ matched: false })),
    "GET /audit": () => json(200, { items: [], nextAfter: null }),
    "PUT /connection/from": take("from"),
    "PUT /connection/to": take("to"),
    "POST /rerun": start,
    "POST /reconcile": start,
    ...answers,
  });
  await screen.findByRole("heading", { name: /^(Run it again|Start a new migration)$/ });
  return page;
}

const button = (name: string) => screen.getByRole("button", { name });
const press = (name: string) => userEvent.click(button(name));
const field = (label: string) => screen.queryByLabelText(label);
const both = [["Run again", "POST /rerun"], ["Check and repair", "POST /reconcile"]] as const;

describe("RunAgain", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  it("f7_try_again_starts_a_new_run", async () => {
    for (const [name, call] of both) {
      const { sent, step, unmount } = await openEnded(ended);
      await press(name);
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([[call, undefined]]);
      unmount();
    }
  });

  it("f7_try_again_starts_a_new_run: a second person was faster", async () => {
    const { sent, step } = await openEnded(ended, { "POST /rerun": () => refusal(409, "INVALID_STATE", "This job is Running.") });
    await press("Run again");
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("This job is Running.");
    expect(within(alert).getByRole("link", { name: "See where this migration is now" })).toBeInTheDocument();
    expect(step()).toBe("results");
    expect(sent()).toHaveLength(1);
  });

  it("sends one call for a double click and for a held Enter", async () => {
    const { sent } = await openEnded(ended, { "POST /rerun": () => new Promise(() => {}) });
    const run = button("Run again");
    await userEvent.dblClick(run);
    expect(fireEvent.keyDown(run, { key: "Enter", repeat: true })).toBe(false);
    expect(sent()).toHaveLength(1);
    expect(run).toHaveTextContent("Starting…");
    expect(run).toHaveAttribute("aria-disabled", "true");
    expect(run).toHaveFocus();
  });

  it("f7_try_again_asks_for_deleted_passwords", async () => {
    for (const [name, call] of both) {
      const { sent, step, unmount } = await openEnded(deleted);
      expect(button(name)).toHaveAttribute("aria-expanded", "false");
      await press(name);
      expect(sent()).toEqual([]);
      expect(button(name)).toHaveAttribute("aria-expanded", "true");
      expect(field(SOURCE)).toHaveFocus();
      const start = button("Start");
      expect(start).toHaveAttribute("aria-disabled", "true");
      expect(start).toHaveAccessibleDescription(`${name} Fill in the 2 fields to start.`);
      await userEvent.type(field(SOURCE)!, "pw-1");
      expect(start).toHaveAttribute("aria-disabled", "true");
      await userEvent.click(start);
      expect(sent()).toEqual([]);
      await userEvent.type(field(DEST)!, "cs-1");
      expect(start).not.toHaveAttribute("aria-disabled", "true");
      expect(start).toHaveAccessibleDescription(name);
      expect(field(SOURCE)).toHaveAccessibleDescription("For the old mailbox");
      expect(screen.getByText("The password and the client secret were deleted when the run ended. Enter them again to start.")).toBeInTheDocument();
      expect(screen.getByRole("link", { name: "How to get a client secret (new tab)" })).toHaveAttribute("href", HELP.graph);
      expect(field(DEST)).toHaveAccessibleDescription("For the new mailbox. This is the secret that you entered when you set up the connection.");
      for (const label of [SOURCE, DEST]) {
        expect(field(label)).toHaveAttribute("type", "password");
        expect(field(label)).toHaveAttribute("autocomplete", "new-password");
      }
      expect(document.body.innerHTML).not.toMatch(/pw-1|cs-1/); // not in a `value` attribute
      await userEvent.click(start);
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([
        ["PUT /connection/from", bodyOf(from, "pw-1")], ["PUT /connection/to", bodyOf(to, "cs-1")], [call, undefined],
      ]);
      expect(field(SOURCE)).not.toBeInTheDocument();
      expect(JSON.stringify([{ ...localStorage }, { ...sessionStorage }, window.location.href])).not.toMatch(/pw-1|cs-1/);
      unmount();
    }
  });

  it("asks for one secret when one is gone, and Enter starts", async () => {
    const { sent, step } = await openEnded({ ...ended, connections: { from: workmail, to } });
    await press("Run again");
    expect(field(SOURCE)).not.toBeInTheDocument();
    expect(button("Start")).toHaveAccessibleDescription(/Fill in the field to start\.$/);
    expect(screen.getByText("The client secret was deleted when the run ended. Enter it again to start.")).toBeInTheDocument();
    await userEvent.type(field(DEST)!, "cs-1{Enter}");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent()).toEqual([["PUT /connection/to", bodyOf(to, "cs-1")], ["POST /rerun", undefined]]);
  });

  it("names a password without an account, and a key of Google", async () => {
    const key: ConnectionView = { ...to, provider: "gmail", auth: "GmailServiceAccountDwd", settings: { accountEmail: "alice@example.org" } };
    const { sent } = await openEnded({ ...ended, connections: { from: { ...from, settings: { preset: "workmail" } }, to: key } });
    await press("Run again");
    expect(screen.getByText("The password and the service account key were deleted when the run ended. Enter them again to start.")).toBeInTheDocument();
    expect(field("Service account JSON")).toHaveAccessibleDescription("For the new mailbox");
    expect(screen.queryByRole("link", { name: /client secret/ })).not.toBeInTheDocument();
    await userEvent.type(field("Password")!, "pw-1");
    fireEvent.input(field("Service account JSON")!, { target: { value: "{}" } });
    expect(field("Service account JSON")).toHaveAttribute("autocomplete", "off");
    await press("Start");
    await waitFor(() => expect(sent()).toHaveLength(3));
    expect(sent()[1]).toEqual(["PUT /connection/to", bodyOf(key, "{}")]);
  });

  it("starts nothing after a refused password, and a second try asks only for what is missing", async () => {
    let isRefused = true;
    const { sent, step } = await openEnded(deleted, {
      "PUT /connection/to": (save) => (isRefused ? refusal(409, "INVALID_STATE", "This is not possible now.") : save({ connections: { from: workmail, to: m365 } })),
    });
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    expect(await screen.findByRole("alert")).toHaveTextContent("This is not possible now.");
    expect(sent().map(([call]) => call)).toEqual(["PUT /connection/from", "PUT /connection/to"]);
    expect(step()).toBe("results");
    expect(within(screen.getByRole("alert")).getByRole("link", { name: "See where this migration is now" })).toBeInTheDocument();
    expect(field(SOURCE)).not.toBeInTheDocument();
    isRefused = false;
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent().map(([call]) => call).slice(2)).toEqual(["PUT /connection/to", "POST /rerun"]);
  });

  it("puts what is wrong with a secret at its field", async () => {
    await openEnded(deleted, { "PUT /connection/to": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { secret: ["This is too long."] }) });
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(field(DEST)).toHaveAccessibleDescription("This is too long."));
    expect(field(DEST)).toHaveFocus();
  });

  it("keeps the way to start when only the start was refused", async () => {
    let isRefused = true;
    const { step } = await openEnded(deleted, {
      "POST /rerun": (save) => (isRefused ? refusal(500, "INTERNAL", "Something went wrong on the server.") : save({ status: "Running" })),
    });
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(document.querySelector("main input[type=password]")).toBeNull();
    // The other button knows it too.
    expect(button("Check and repair")).not.toHaveAttribute("aria-expanded");
    isRefused = false;
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
  });

  it("says at each button what it does", async () => {
    await openEnded(ended);
    expect(button("Run again")).toHaveAccessibleDescription(/It copies mail that is new/);
    expect(button("Check and repair")).toHaveAccessibleDescription(/compares both mailboxes/);
  });

  it("closes its fields with Cancel, and is not the strongest button while they are open", async () => {
    const { sent } = await openEnded(deleted);
    expect(button("Run again")).toHaveClass("bg-primary");
    await press("Run again");
    expect(button("Run again")).not.toHaveClass("bg-primary");
    await userEvent.type(field(SOURCE)!, "pw-1");
    expect(button("Cancel")).not.toHaveClass("bg-primary");
    await press("Cancel");
    expect(field(SOURCE)).not.toBeInTheDocument();
    expect(button("Run again")).toHaveFocus();
    expect(button("Run again")).toHaveClass("bg-primary");
    await press("Run again");
    expect(field(SOURCE)).toHaveValue("");
    // What was written before does not count.
    await userEvent.type(field(DEST)!, "cs-1");
    expect(button("Start")).toHaveAttribute("aria-disabled", "true");
    expect(sent()).toEqual([]);
  });

  it("does not cancel what has begun", async () => {
    await openEnded(deleted, { "PUT /connection/from": () => new Promise(() => {}) });
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    expect(button("Cancel")).toHaveAttribute("aria-disabled", "true");
    await press("Cancel");
    expect(field(SOURCE)).toBeInTheDocument();
  });

  it("speaks of two passwords when both are gone, and of all mailboxes in a batch", async () => {
    const imap = { ...from, settings: { ...from.settings, accountEmail: "alice@example.org" } };
    const first = await openEnded({ ...ended, connections: { from, to: imap } });
    await press("Run again");
    expect(screen.getByText("The two passwords were deleted when the run ended. Enter them again to start.")).toBeInTheDocument();
    first.unmount();
    await openEnded({ ...deleted, mailboxCount: 3, connections: { from: m365, to } });
    await press("Run again");
    expect(field(DEST)).toHaveAccessibleDescription(/^For the new mailboxes\. /);
  });

  it("asks anew after its fields were closed", async () => {
    const { sent } = await openEnded(deleted);
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Run again");
    expect(field(SOURCE)).not.toBeInTheDocument();
    await press("Run again");
    expect(field(SOURCE)).toHaveValue("");
    expect(button("Start")).toHaveAttribute("aria-disabled", "true");
    expect(sent()).toEqual([]);
  });

  it("asks again for a secret that was deleted between the two calls", async () => {
    const { sent, step } = await openEnded(deleted, {
      "POST /rerun": async (save) => {
        await waitFor(() => expect(field(SOURCE)).not.toBeInTheDocument()); // a real answer is slower than the page
        save({ connections: { from, to: m365 } });
        return refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.");
      },
    });
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(field(SOURCE)).toHaveValue(""));
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("Test the connection first.");
    expect(within(alert).queryByRole("link")).not.toBeInTheDocument(); // the field is here
    expect(field(DEST)).not.toBeInTheDocument();
    expect(button("Start")).toHaveAttribute("aria-disabled", "true");
    expect(step()).toBe("results");
    expect(sent()).toHaveLength(3);
  });

  it("opens the run also when its button is pressed while it starts", async () => {
    let begin = () => {};
    const { step } = await openEnded(deleted, {
      "POST /rerun": (save) => new Promise((resolve) => { begin = () => resolve(save({ status: "Running", finishedAt: null })); }),
    });
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(document.querySelector("main input[type=password]")).toBeNull());
    await press("Run again");
    expect(button("Run again")).toHaveAttribute("aria-expanded", "true");
    begin();
    await waitFor(() => expect(step()).toBe("run"));
  });

  it("asks for one secret in a batch that signs in with one", async () => {
    await openEnded({ ...deleted, mailboxCount: 3, connections: { from: { ...from, auth: "GmailServiceAccountDwd", provider: "gmail" }, to: m365 } });
    await press("Run again");
    expect(field("Service account JSON")).toHaveFocus();
  });

  it("asks for the secrets that were deleted while the page was open", async () => {
    const { sent } = await openEnded(ended, {
      "POST /rerun": (save) => {
        save({ connections: { from, to: m365 } });
        return refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.");
      },
    });
    await press("Run again");
    await waitFor(() => expect(field(SOURCE)).toHaveFocus());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(sent()).toHaveLength(1);
  });

  it("shows a refusal for which it has no field", async () => {
    await openEnded(ended, { "POST /rerun": () => refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.") });
    await press("Run again");
    expect(await screen.findByRole("alert")).toHaveTextContent("Test the connection first.");
    expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();
  });

  it.each<[string, Partial<Migration>]>([["three mailboxes", { mailboxCount: 3 }], ["a batch of one", { isBatch: true }]])(
    "has no button when each mailbox needs its own password: %s", async (_, job) => {
      await openEnded({ ...deleted, ...job });
      const text = screen.getByRole("heading", { name: "Start a new migration" }).closest("section")!;
      expect(text).toHaveTextContent("it needs a password for each mailbox, and the passwords were deleted when the run ended.");
      expect(within(text).getByRole("link")).toHaveAttribute("href", "/migrations/new");
      expect(screen.queryByRole("button", { name: /Run again|Check and repair/ })).not.toBeInTheDocument();
    },
  );
});
