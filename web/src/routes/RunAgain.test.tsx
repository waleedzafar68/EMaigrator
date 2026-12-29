import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectionView, MailboxProgress, Migration } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { HELP } from "../lib/help";
import { aMailbox, someResults } from "../test/fixtures";
import { authFailed, m365, openStep, ready, workmail } from "../test/wizard";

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
  await screen.findByRole("heading", { name: /^(Run it again|What to do next|Start a new migration)$/ });
  return page;
}

/** Another answer for the list of mailboxes from now on, or `null` for the one of before. */
function fakeMailboxes(answer: () => Response | null) {
  const { fetch } = globalThis;
  vi.stubGlobal("fetch", (url: string, init: RequestInit) => {
    const other = url.endsWith("/mailboxes") ? answer() : null;
    return other ? Promise.resolve(other) : fetch(url, init);
  });
}

const button = (name: string) => screen.getByRole("button", { name });
const press = (name: string) => userEvent.click(button(name));
const field = (label: string) => screen.queryByLabelText(label);
const both = [["Run a second pass", "POST /rerun"], ["Check and repair", "POST /reconcile"]] as const;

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
    await press("Run a second pass");
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("This job is Running.");
    expect(within(alert).getByRole("link", { name: "See where this migration is now" })).toBeInTheDocument();
    expect(step()).toBe("results");
    expect(sent()).toHaveLength(1);
  });

  it("sends one call for a double click and for a held Enter", async () => {
    const { sent } = await openEnded(ended, { "POST /rerun": () => new Promise(() => {}) });
    const run = button("Run a second pass");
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
      expect(start).toHaveAccessibleDescription(`${name} 2 of 2 fields are empty. Next: ${SOURCE}.`);
      await userEvent.type(field(SOURCE)!, "pw-1");
      expect(start).toHaveAttribute("aria-disabled", "true");
      expect(start).toHaveAccessibleDescription(`${name} 1 of 2 fields is empty. Next: ${DEST}.`);
      await userEvent.click(start);
      expect(sent()).toEqual([]);
      await userEvent.type(field(DEST)!, "cs-1");
      expect(start).not.toHaveAttribute("aria-disabled", "true");
      expect(start).toHaveAccessibleDescription(name);
      expect(field(SOURCE)).toHaveAccessibleDescription("For the old mailbox");
      expect(screen.getByText("The password and the client secret can no longer be used. Enter them again to start.")).toBeInTheDocument();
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
    await press("Run a second pass");
    expect(field(SOURCE)).not.toBeInTheDocument();
    expect(button("Start")).toHaveAccessibleDescription(/Fill in the field to start\.$/);
    expect(screen.getByText("The client secret can no longer be used. Enter it again to start.")).toBeInTheDocument();
    await userEvent.type(field(DEST)!, "cs-1{Enter}");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent()).toEqual([["PUT /connection/to", bodyOf(to, "cs-1")], ["POST /rerun", undefined]]);
  });

  it("names a password without an account, and a key of Google", async () => {
    const key: ConnectionView = { ...to, provider: "gmail", auth: "GmailServiceAccountDwd", settings: { accountEmail: "alice@example.org" } };
    const { sent } = await openEnded({ ...ended, connections: { from: { ...from, settings: { preset: "workmail" } }, to: key } });
    await press("Run a second pass");
    expect(screen.getByText("The password and the service account key can no longer be used. Enter them again to start.")).toBeInTheDocument();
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
    await press("Run a second pass");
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
    await press("Run a second pass");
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
    await press("Run a second pass");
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
    expect(button("Run a second pass")).toHaveAccessibleDescription(/A second pass copies new mail/);
    expect(button("Check and repair")).toHaveAccessibleDescription(/compares both mailboxes/);
  });

  it("closes its fields with Cancel, and is not the strongest button while they are open", async () => {
    const { sent } = await openEnded(deleted);
    expect(button("Run a second pass")).toHaveClass("bg-primary");
    await press("Run a second pass");
    expect(button("Run a second pass")).not.toHaveClass("bg-primary");
    await userEvent.type(field(SOURCE)!, "pw-1");
    expect(button("Cancel")).not.toHaveClass("bg-primary");
    await press("Cancel");
    expect(field(SOURCE)).not.toBeInTheDocument();
    expect(button("Run a second pass")).toHaveFocus();
    expect(button("Run a second pass")).toHaveClass("bg-primary");
    await press("Run a second pass");
    expect(field(SOURCE)).toHaveValue("");
    // What was written before does not count.
    await userEvent.type(field(DEST)!, "cs-1");
    expect(button("Start")).toHaveAttribute("aria-disabled", "true");
    expect(sent()).toEqual([]);
  });

  it("does not cancel what has begun", async () => {
    await openEnded(deleted, { "PUT /connection/from": () => new Promise(() => {}) });
    await press("Run a second pass");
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
    await press("Run a second pass");
    expect(screen.getByText("The two passwords can no longer be used. Enter them again to start.")).toBeInTheDocument();
    first.unmount();
    await openEnded({ ...deleted, mailboxCount: 3, connections: { from: m365, to } });
    await press("Run a second pass");
    expect(field(DEST)).toHaveAccessibleDescription(/^For the new mailboxes\. /);
  });

  it("asks anew after its fields were closed", async () => {
    const { sent } = await openEnded(deleted);
    await press("Run a second pass");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Run a second pass");
    expect(field(SOURCE)).not.toBeInTheDocument();
    await press("Run a second pass");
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
    await press("Run a second pass");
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
    await press("Run a second pass");
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(document.querySelector("main input[type=password]")).toBeNull());
    await press("Run a second pass");
    expect(button("Run a second pass")).toHaveAttribute("aria-expanded", "true");
    begin();
    await waitFor(() => expect(step()).toBe("run"));
  });

  it("asks for one secret in a batch that signs in with one", async () => {
    await openEnded({ ...deleted, mailboxCount: 3, connections: { from: { ...from, auth: "GmailServiceAccountDwd", provider: "gmail" }, to: m365 } });
    await press("Run a second pass");
    expect(field("Service account JSON")).toHaveFocus();
  });

  it("asks for the secrets that were deleted while the page was open", async () => {
    const { sent } = await openEnded(ended, {
      "POST /rerun": (save) => {
        save({ connections: { from, to: m365 } });
        return refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.");
      },
    });
    await press("Run a second pass");
    await waitFor(() => expect(field(SOURCE)).toHaveFocus());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(sent()).toHaveLength(1);
  });

  it("shows a refusal for which it has no field", async () => {
    await openEnded(ended, { "POST /rerun": () => refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.") });
    await press("Run a second pass");
    expect(await screen.findByRole("alert")).toHaveTextContent("Test the connection first.");
    expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();
  });

  const three: Answers = {
    "GET /mailboxes": () => json(200, ["alice@example.com", "b@example.com", "c@example.com"].map((source, i) =>
      aMailbox({ id: `m${i}`, source, dest: source.replace(".com", ".org"), status: "Completed" }))),
  };
  const batch: Partial<Migration> = { ...deleted, isBatch: true, mailboxCount: 3 };
  const passwordOf = (user: string) => field(`Password for ${user}@example.com`);
  const sourceConnection = { auth: from.auth, settings: from.settings };
  const scope = {
    isBatch: true, includeFolders: [], excludeFolders: [], since: null, before: null, storeSubjects: false, keepSecretsUntil: null, sourceConnection,
  };
  const pair = (user: string) => ({ sourceMailbox: `${user}@example.com`, destMailbox: `${user}@example.org`, sourceSecret: `pw-${user}` });
  const taken: Answers = { ...three, "PUT /scope": (save) => save({}) };

  it("g63_run_again_asks_for_every_password", async () => {
    for (const [name, call] of both) {
      const { sent, step, unmount } = await openEnded(batch, taken);
      await press(name);
      await waitFor(() => expect(field(SOURCE)).toHaveFocus());
      const fields = [passwordOf("alice"), passwordOf("b"), passwordOf("c"), field(DEST)];
      expect(screen.getByText(/can no longer be used/)).toHaveTextContent(
        "The passwords of 3 mailboxes and the client secret can no longer be used. Enter them again to start. "
        + "The mailbox passwords are those of the old mailboxes. Mail that is already there is not copied twice.",
      );
      for (const user of ["alice", "b", "c"]) expect(passwordOf(user)).not.toHaveAccessibleDescription();
      // Below the fields that it takes away, and closed: nobody needs it.
      const csv = screen.getByLabelText("CSV file");
      expect(csv.compareDocumentPosition(passwordOf("c")!)).toBe(Node.DOCUMENT_POSITION_PRECEDING);
      expect(csv).not.toBeVisible();
      await userEvent.click(screen.getByText("Use a CSV file instead"));
      expect(csv).toBeVisible();
      expect(csv.closest("div")!.parentElement).toHaveTextContent(
        "It replaces the password fields of the old mailboxes, except that of alice@example.com, and needs a row for each of them. "
        + "More rows of this migration do no harm. You can use the file from the setup again if its passwords are still right. Up to 5 MiB and 10,000 pairs.",
      );
      expect(document.querySelectorAll("main input[type=password]")).toHaveLength(4);
      expect(button("Start")).toHaveAccessibleDescription(`${name} 4 of 4 fields are empty. Next: ${SOURCE}.`);
      for (const [i, text] of ["pw-alice", "pw-b", "pw-c", "cs-1"].entries()) {
        expect(button("Start")).toHaveAttribute("aria-disabled", "true");
        await userEvent.type(fields[i]!, text);
      }
      expect(button("Start")).not.toHaveAttribute("aria-disabled", "true");
      await press("Start");
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([
        ["PUT /scope", { ...scope, pairs: [pair("b"), pair("c")] }],
        ["PUT /connection/from", bodyOf(from, "pw-alice")], ["PUT /connection/to", bodyOf(to, "cs-1")], [call, undefined],
      ]);
      unmount();
    }
  });

  it("g63_run_again_asks_for_every_password: from a CSV file", async () => {
    const { sent, step } = await openEnded(batch, taken);
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    await userEvent.type(passwordOf("b")!, "typed before");
    const file = new File(["x"], "pairs.csv", { type: "text/csv" });
    await userEvent.upload(screen.getByLabelText("CSV file"), file);
    await waitFor(() => expect(passwordOf("b")).not.toBeVisible());
    expect(button("Start")).toHaveAccessibleDescription(/ 2 of 2 fields are empty\. Next: Password for alice@example\.com\.$/);
    // Without the file its fields are back, with what was typed.
    await userEvent.click(screen.getByLabelText("CSV file"));
    expect(passwordOf("b")).toBeVisible();
    expect(passwordOf("b")).toHaveValue("typed before");
    expect(button("Start")).toHaveAccessibleDescription(/ 3 of 4 fields are empty\. Next: Password for alice@example\.com\.$/);
    await userEvent.upload(screen.getByLabelText("CSV file"), file);
    await userEvent.type(field(SOURCE)!, "pw-alice");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent().map(([call]) => call)).toEqual(["PUT /scope", "PUT /connection/from", "PUT /connection/to", "POST /rerun"]);
    const body = sent()[0][1] as FormData;
    expect([...body.keys()]).toEqual(["file", "scope"]);
    expect(await (body.get("file") as File).text()).toBe("x");
    expect(JSON.parse(body.get("scope") as string)).toEqual({ ...scope, pairs: [] });
  });

  it("sends every password again after a call that failed", async () => {
    let isRefused = true;
    const { sent, step } = await openEnded(batch, {
      ...taken,
      "PUT /connection/to": (save) => (isRefused ? refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { secret: ["This is too long."] }) : save({})),
    });
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    for (const user of ["alice", "b", "c"]) await userEvent.type(passwordOf(user)!, `pw-${user}`);
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(field(DEST)).toHaveAccessibleDescription("This is too long."));
    expect(document.querySelectorAll("main input[type=password]")).toHaveLength(4);
    isRefused = false;
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
    const calls = ["PUT /scope", "PUT /connection/from", "PUT /connection/to"];
    expect(sent().map(([call]) => call)).toEqual([...calls, ...calls, "POST /rerun"]);
    expect(sent()[3]).toEqual(sent()[0]);
  });

  it("asks for the passwords of the pairs when only they are gone", async () => {
    const { sent } = await openEnded({ ...batch, connections: { from: workmail, to: m365 } }, {
      ...taken, "POST /rerun": () => refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first."),
    });
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    expect(field(SOURCE)).not.toBeInTheDocument();
    expect(field(DEST)).not.toBeInTheDocument();
    expect(sent()).toHaveLength(1);
  });

  /** The passwords of `b` and `c` that the server has, and why the last run could not use one. */
  const stored = (b: Partial<MailboxProgress>, c: Partial<MailboxProgress>, alice: Partial<MailboxProgress> = {}): Answers => ({
    ...taken,
    "GET /mailboxes": () => json(200, [alice, b, c].map((more, i) => {
      const user = ["alice", "b", "c"][i];
      return aMailbox({ id: `m${i}`, source: `${user}@example.com`, dest: `${user}@example.org`, status: "Completed", hasSecret: i > 0, ...more });
    })),
  });
  const fields = () => document.querySelectorAll("main input[type=password]").length;
  const refused = { status: "Failed" as const, error: authFailed };

  it("asks in a batch only for what is gone, and names only that", async () => {
    // The call for the client secret was broken off.
    let page = await openEnded({ ...batch, connections: { from: workmail, to } }, stored({}, {}));
    await press("Run a second pass");
    await waitFor(() => expect(field(DEST)).toHaveFocus());
    expect(fields()).toBe(1);
    expect(screen.getByText("The client secret can no longer be used. Enter it again to start.")).toBeInTheDocument();
    expect(screen.queryByLabelText("CSV file")).not.toBeInTheDocument();
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(page.step()).toBe("run"));
    expect(page.sent()).toEqual([["PUT /connection/to", bodyOf(to, "cs-1")], ["POST /rerun", undefined]]);
    page.unmount();

    page = await openEnded({ ...batch, connections: { from: workmail, to } }, stored(gone, {}));
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    expect(fields()).toBe(2);
    expect(passwordOf("b")).toHaveFocus(); // and not the file, which nobody has to choose
    expect(screen.getByText(/can no longer be used/).textContent).toBe(
      "The password of 1 mailbox and the client secret can no longer be used. Enter them again to start. "
      + "The mailbox password is that of the old mailbox. Mail that is already there is not copied twice.",
    );
    await userEvent.type(passwordOf("b")!, "pw-b");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(page.step()).toBe("run"));
    expect(page.sent()).toEqual([["PUT /scope", { ...scope, pairs: [pair("b")] }], ["PUT /connection/to", bodyOf(to, "cs-1")], ["POST /rerun", undefined]]);
  });

  it("shows a stored secret that was refused, with the reason, and can start without a new one", async () => {
    const REASON = "The mail server refused the sign-in. Enter the right password, or leave this empty to use the stored one again.";
    for (const typed of ["", "pw-new"]) {
      const { sent, step, unmount } = await openEnded({ ...ended, status: "Failed" }, { "GET /mailboxes": () => json(200, [aMailbox(refused)]) });
      await press("Run again");
      expect(sent()).toEqual([]);
      expect(fields()).toBe(1);
      expect(field(SOURCE)).toHaveFocus();
      expect(field(SOURCE)).toHaveAccessibleDescription(`${REASON} For the old mailbox.`);
      expect(screen.getByText(`${REASON} For the old mailbox.`)).toHaveClass("text-error");
      expect(screen.queryByText(/can no longer be used/)).not.toBeInTheDocument();
      expect(button("Start")).not.toHaveAttribute("aria-disabled", "true");
      if (typed) await userEvent.type(field(SOURCE)!, typed);
      await press("Start");
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([...(typed ? [["PUT /connection/from", bodyOf(workmail, typed)]] : []), ["POST /rerun", undefined]]);
      unmount();
    }
    // That of one mailbox of a batch is not that of the connection.
    const { sent, step } = await openEnded({ ...batch, status: "Partial", connections: { from: workmail, to } }, stored({}, refused));
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("c")).toHaveAccessibleDescription(REASON));
    expect(fields()).toBe(2);
    expect(passwordOf("c")).not.toBeRequired();
    expect(button("Start")).toHaveAccessibleDescription(`Run a second pass Still empty: ${DEST}.`);
    await userEvent.type(field(DEST)!, "cs-1");
    await userEvent.type(passwordOf("c")!, "pw-c");
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent().map(([call]) => call)).toEqual(["PUT /scope", "PUT /connection/to", "POST /rerun"]);
    expect(sent()[0][1]).toEqual({ ...scope, pairs: [pair("c")] });
  });

  it("opens the fields of a batch when every secret is stored and some were refused, and sends only what was typed", async () => {
    const all = { ...batch, status: "Partial" as const, connections: { from: workmail, to: m365 } };
    for (const [alice, count] of [[{}, 1], [refused, 2]] as const) {
      const { sent, step, unmount } = await openEnded(all, stored({}, refused, alice));
      await press("Run a second pass");
      await waitFor(() => expect(passwordOf("c")).toBeInTheDocument());
      expect(fields()).toBe(count);
      expect(screen.queryByText(/can no longer be used/)).not.toBeInTheDocument();
      expect(sent()).toEqual([]);
      await press("Start");
      await waitFor(() => expect(step()).toBe("run"));
      expect(sent()).toEqual([["POST /rerun", undefined]]);
      unmount();
    }
  });

  it("says at the field of a secret that is gone why it was refused before", async () => {
    const secret = { ...authFailed, code: "GRAPH_SIGN_IN_REFUSED", diagnosis: "Microsoft 365 refused the sign-in of the app." };
    const page = await openEnded({ ...deleted, status: "Failed" }, { "GET /mailboxes": () => json(200, [aMailbox({ status: "Failed", error: secret })]) });
    await press("Run again");
    expect(field(DEST)).toHaveAccessibleDescription("Microsoft 365 refused the sign-in of the app. Enter the right client secret. For the new mailbox.");
    expect(field(SOURCE)).toHaveAccessibleDescription("For the old mailbox");
    page.unmount();
    // Nobody can know which of the two it was. Only the hint tells two fields for the same address apart.
    await openEnded({ ...ended, status: "Failed", connections: { from: workmail, to: workmail } }, { "GET /mailboxes": () => json(200, [aMailbox(refused)]) });
    await press("Run again");
    const [old, other] = screen.getAllByLabelText(SOURCE);
    expect(old).toHaveAccessibleDescription(/^One of the two sign-ins was refused\. .* For the old mailbox\.$/);
    expect(other).toHaveAccessibleDescription(/^One of the two sign-ins was refused\. .* For the new mailbox\.$/);
  });

  it("asks only for the password that was refused when the code names its mailbox", async () => {
    const both = { from: workmail, to: { ...workmail, settings: { ...workmail.settings, accountEmail: "all@example.org" } } };
    const at = (side: string) => ({ ...refused, error: { ...authFailed, detail: `imap:auth-failed:${side}` } });
    const hint = `${authFailed.diagnosis} Enter the right password, or leave this empty to use the stored one again.`;
    for (const [side, label] of [["old-mailbox", SOURCE], ["new-mailbox", "Password for all@example.org"]]) {
      const page = await openEnded({ ...ended, status: "Failed", connections: both }, { "GET /mailboxes": () => json(200, [aMailbox(at(side))]) });
      await press("Run again");
      expect(fields()).toBe(1);
      expect(field(label)).toHaveAccessibleDescription(expect.stringContaining(hint));
      page.unmount();
    }
    // All pairs of a batch go into this one account. Their own passwords are not what is wrong.
    await openEnded({ ...batch, status: "Partial", connections: both }, stored(at("new-mailbox"), at("new-mailbox")));
    await press("Run a second pass");
    await waitFor(() => expect(field("Password for all@example.org")).toBeInTheDocument());
    expect(fields()).toBe(1);
  });

  it("marks the refused key of Google like a refused password", async () => {
    const key: ConnectionView = { ...m365, provider: "gmail", auth: "GmailServiceAccountDwd" };
    const error = { ...authFailed, code: "GMAIL_ADDRESS_OR_KEY_REFUSED", diagnosis: "Google refused the key." };
    await openEnded({ ...ended, status: "Failed", connections: { from: workmail, to: key } }, { "GET /mailboxes": () => json(200, [aMailbox({ status: "Failed", error })]) });
    await press("Run again");
    expect(field("Service account JSON")).toHaveClass("border-destructive");
    expect(screen.getByText(/^Google refused the key\. Enter/)).toHaveClass("text-error");
  });

  it("counts the password of a connection whose account is not in the list", async () => {
    // The account of the connection is not in the list.
    const boxes = [gone, { hasSecret: true }].map((more, i) => aMailbox({ id: `m${i}`, source: `${"bc"[i]}@example.com`, status: "Completed", ...more }));
    await openEnded({ ...batch, mailboxCount: 2, connections: { from, to: m365 } }, { "GET /mailboxes": () => json(200, boxes) });
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    expect(screen.getByText(/can no longer be used/)).toHaveTextContent(
      "The passwords of 2 mailboxes can no longer be used. Enter them again to start. They are the passwords of the old mailboxes. Mail that is already there is not copied twice.",
    );
    expect(passwordOf("c")).not.toBeInTheDocument();
  });

  it("says first what is wrong when one password is gone or was refused", async () => {
    const TWICE = "Mail that is already there is not copied twice.";
    const GONE = "The password of 1 mailbox can no longer be used. Enter it again to start.";
    for (const [b, c, text] of [
      [gone, {}, `${GONE} It is the password of the old mailbox. ${TWICE}`],
      [refused, {}, `The sign-in of 1 mailbox was refused. The mailbox password is that of the old mailbox. ${TWICE}`],
      [gone, refused, `The sign-in of 1 mailbox was refused. ${GONE} The mailbox passwords are those of the old mailboxes. ${TWICE}`],
    ] as const) {
      const { unmount } = await openEnded({ ...batch, status: "Partial", connections: { from: workmail, to: m365 } }, {
        ...stored(b, c), "POST /rerun": () => refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first."),
      });
      await press("Run a second pass");
      await waitFor(() => expect(passwordOf("b")).toHaveFocus());
      expect(document.querySelector("main form p")!.textContent).toBe(text);
      // No field of the connection stays, so there is no exception.
      expect(screen.getByLabelText("CSV file")).toHaveAccessibleDescription(/ It replaces the password fields of the old mailboxes and needs a row for each of them\. /);
      unmount();
    }
  });

  it("saves no pair when the batch has only the mailbox of the connection", async () => {
    const { sent, step } = await openEnded({ ...batch, mailboxCount: 1 }, { "GET /mailboxes": () => json(200, [aMailbox({ source: "Alice@example.com" })]) });
    await press("Run a second pass");
    await waitFor(() => expect(field(SOURCE)).toBeInTheDocument());
    expect(screen.queryByLabelText("CSV file")).not.toBeInTheDocument();
    await userEvent.type(field(SOURCE)!, "pw-alice");
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent().map(([call]) => call)).toEqual(["PUT /connection/from", "PUT /connection/to", "POST /rerun"]);
  });

  it("takes the passwords of more than 200 mailboxes only from a file", async () => {
    const boxes = Array.from({ length: 202 }, (_, n) => aMailbox({ id: `m${n}`, source: `u${n}@example.com` }));
    await openEnded({ ...batch, mailboxCount: 202 }, { "GET /mailboxes": () => json(200, boxes) });
    await press("Run a second pass");
    await waitFor(() => expect(screen.getByLabelText("CSV file")).toBeRequired());
    expect(document.querySelectorAll("main input[type=password]")).toHaveLength(2);
    expect(button("Start")).toHaveAccessibleDescription(/Choose the CSV file\. 2 of 2 fields are empty\. Next: Password for alice@example\.com\.$/);
    const csv = screen.getByLabelText("CSV file");
    expect(csv).toHaveAccessibleDescription(
      /\. Its passwords are for all mailboxes except alice@example\.com\. You can use the file from the setup again if its passwords are still right\. Up to/,
    );
    // It is needed, so it stands open and first.
    expect(csv).toBeVisible();
    expect(screen.queryByText("Use a CSV file instead")).not.toBeInTheDocument();
    expect(csv.compareDocumentPosition(field(SOURCE)!)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(screen.getByText(/can no longer be used/)).toHaveTextContent(
      "The passwords of 203 mailboxes and the client secret can no longer be used. Choose a CSV file with the right passwords. The mailbox passwords",
    );
    await userEvent.type(field(SOURCE)!, "pw-1");
    await userEvent.type(field(DEST)!, "cs-1");
    expect(button("Start")).toHaveAccessibleDescription(/ Choose the CSV file to start\.$/);
  });

  it("says that more than 200 mailboxes were refused, and can start with their stored passwords", async () => {
    const REFUSED = "The sign-in of 201 mailboxes was refused. ";
    const CHOOSE = "Choose a CSV file with the right passwords";
    for (const isOneGone of [false, true]) {
      const boxes = Array.from({ length: 202 }, (_, n) => aMailbox({ id: `m${n}`, source: `u${n}@example.com`, hasSecret: n > 0 || !isOneGone, ...(n ? refused : {}) }));
      const { sent, step, unmount } = await openEnded({ ...batch, mailboxCount: 202, connections: { from: workmail, to: m365 } }, { "GET /mailboxes": () => json(200, boxes) });
      await press("Run a second pass");
      await waitFor(() => expect(screen.getByLabelText("CSV file")).toBeInTheDocument());
      const text = screen.getByText(/^The sign-in of/).textContent;
      if (isOneGone) {
        expect(text).toContain(`${REFUSED}The password of 1 mailbox can no longer be used. ${CHOOSE}. The mailbox`);
        expect(button("Start")).toHaveAttribute("aria-disabled", "true");
      } else {
        expect(text).toContain(`${REFUSED}${CHOOSE}, or start without a file to use the stored ones again. The mailbox`);
        await press("Start");
        await waitFor(() => expect(step()).toBe("run"));
        expect(sent()).toEqual([["POST /rerun", undefined]]);
      }
      unmount();
    }
  });

  it("stays closed when the mailboxes cannot be read", async () => {
    let isFirst = true;
    const boxes = three["GET /mailboxes"];
    const { sent } = await openEnded(batch, { "GET /mailboxes": boxes });
    fakeMailboxes(() => (isFirst ? refusal(500, "INTERNAL", "Something went wrong on the server.") : null));
    await press("Run a second pass");
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(button("Run a second pass")).toHaveAttribute("aria-expanded", "false");
    isFirst = false;
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    expect(sent()).toEqual([]);
  });

  it("asks for every secret that went while the page was open, also in a batch", async () => {
    const { sent, step } = await openEnded({ ...batch, connections: { from: workmail, to: m365 } }, {
      ...taken,
      "POST /rerun": (save) => {
        if (sent().length > 1) return save({ status: "Running" });
        save({ connections: { from, to } });
        return refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.");
      },
    });
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    for (const user of ["alice", "b", "c"]) await userEvent.type(passwordOf(user)!, `pw-${user}`);
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent().map(([call]) => call)).toEqual(["POST /rerun", "PUT /scope", "PUT /connection/from", "PUT /connection/to", "POST /rerun"]);
  });

  it("reads the job anew when its fields open, because a secret can be gone since the page was read", async () => {
    const page = await openEnded({ ...batch, status: "Partial", connections: { from: workmail, to: m365 } }, stored(gone, refused));
    page.save({ connections: { from, to } });
    await press("Run a second pass");
    await waitFor(() => expect(fields()).toBe(4));
    expect(page.sent()).toEqual([]);
  });

  it("gives a secret that goes while the fields are open its field at once, and keeps what was typed", async () => {
    let boxes = stored(gone, refused);
    let tries = 0;
    const { sent, step } = await openEnded({ ...batch, status: "Partial", connections: { from: workmail, to } }, {
      ...taken,
      "GET /mailboxes": (save) => boxes!["GET /mailboxes"](save),
      "PUT /scope": (save) => { boxes = stored({}, refused); return save({}); },
      "POST /rerun": (save) => {
        if (++tries > 1) return save({ status: "Running" });
        save({ connections: { from, to: m365 } });
        return refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.");
      },
    });
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    expect(field(SOURCE)).not.toBeInTheDocument();
    for (const user of ["b", "c"]) await userEvent.type(passwordOf(user)!, `pw-${user}`);
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    expect(await screen.findByRole("alert")).toHaveTextContent("The password is still missing.");
    expect(field(SOURCE)).toHaveValue("");
    expect(passwordOf("c")).toHaveValue("pw-c");
    for (const taken of [passwordOf("b"), field(DEST)]) expect(taken).not.toBeInTheDocument();
    expect(button("Start")).toHaveAccessibleDescription(`Run a second pass Still empty: ${SOURCE}.`);
    await userEvent.type(field(SOURCE)!, "pw-alice");
    await press("Start");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent().slice(3)).toEqual([["PUT /scope", { ...scope, pairs: [pair("c")] }], ["PUT /connection/from", bodyOf(from, "pw-alice")], ["POST /rerun", undefined]]);
  });

  it("forgets the file when its field goes", async () => {
    let boxes = stored(gone, gone);
    let isSaved = false;
    const { sent } = await openEnded({ ...batch, connections: { from: workmail, to: m365 } }, {
      ...taken,
      "GET /mailboxes": (save) => boxes!["GET /mailboxes"](save),
      "PUT /scope": (save) => { boxes = stored({}, {}); isSaved = true; return save({}); },
      "POST /rerun": (save) => { if (isSaved) save({ connections: { from: workmail, to } }); return refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first."); },
    });
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    await userEvent.upload(screen.getByLabelText("CSV file"), new File(["x"], "pairs.csv", { type: "text/csv" }));
    await waitFor(() => expect(passwordOf("b")).not.toBeVisible());
    await press("Start");
    expect(await screen.findByRole("alert")).toHaveTextContent("The client secret is still missing.");
    expect(screen.queryByLabelText("CSV file")).not.toBeInTheDocument();
    const before = sent().length;
    await userEvent.type(field(DEST)!, "cs-1");
    await press("Start");
    await waitFor(() => expect(sent()).toHaveLength(before + 2));
    expect(sent().slice(before).map(([call]) => call)).toEqual(["PUT /connection/to", "POST /rerun"]);
  });

  it("does not call a field empty that still shows its text", async () => {
    const { sent } = await openEnded({ ...ended, status: "Failed" }, {
      "GET /mailboxes": () => json(200, [aMailbox(refused)]),
      "POST /rerun": (save) => { save({ connections: { from, to } }); return refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first."); },
    });
    await press("Run again");
    await userEvent.type(field(SOURCE)!, "pw-new");
    await press("Start");
    await waitFor(() => expect(field(DEST)).toHaveValue(""));
    expect(field(SOURCE)).toHaveValue("pw-new");
    expect(button("Start")).toHaveAccessibleDescription(`Run again 1 of 2 fields is empty. Next: ${DEST}.`);
    expect(sent()).toHaveLength(2);
  });

  it("says where a password is missing: in the file or in the fields", async () => {
    await openEnded({ ...batch, connections: { from, to: m365 } }, { ...taken, "POST /rerun": () => refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first.") });
    await press("Run a second pass");
    await waitFor(() => expect(passwordOf("b")).toBeInTheDocument());
    for (const user of ["alice", "b", "c"]) await userEvent.type(passwordOf(user)!, `pw-${user}`);
    await press("Start");
    expect(await screen.findByRole("alert")).toHaveTextContent("A password is still missing. Each mailbox of this migration needs one.");
    expect(passwordOf("b")).toHaveValue("pw-b");
    expect(button("Start")).not.toHaveAttribute("aria-disabled", "true"); // no field is empty
    await userEvent.upload(screen.getByLabelText("CSV file"), new File(["x"], "pairs.csv", { type: "text/csv" }));
    await waitFor(() => expect(passwordOf("b")).not.toBeVisible());
    await press("Start");
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(
      "The CSV file has no password for at least one mailbox. Add a row for each mailbox that has a password field here, then choose the file again.",
    ));
    expect(passwordOf("b")).toBeVisible(); // the text speaks of it
    expect(screen.getByLabelText<HTMLInputElement>("CSV file").files).toHaveLength(0);
  });

  it("asks for a row for each mailbox when the page has no field for each", async () => {
    const boxes = Array.from({ length: 202 }, (_, n) => aMailbox({ id: `m${n}`, source: `u${n}@example.com` }));
    await openEnded({ ...batch, mailboxCount: 202, connections: { from: workmail, to: m365 } }, {
      ...taken, "GET /mailboxes": () => json(200, boxes), "POST /rerun": () => refusal(409, "CONNECTION_NOT_TESTED", "Test the connection first."),
    });
    await press("Run a second pass");
    await userEvent.upload(await screen.findByLabelText("CSV file"), new File(["x"], "pairs.csv", { type: "text/csv" }));
    await waitFor(() => expect(button("Start")).not.toHaveAttribute("aria-disabled", "true"));
    fireEvent.submit(document.querySelector("main form")!); // jsdom calls a required file field empty
    expect(await screen.findByRole("alert")).toHaveTextContent("Add a row for each mailbox of this migration, then choose the file again.");
  });

  it("begins at a refused password, also when another secret is gone", async () => {
    const one = await openEnded({ ...ended, status: "Failed", connections: { from: workmail, to } }, { "GET /mailboxes": () => json(200, [aMailbox(refused)]) });
    await press("Run again");
    expect(field(SOURCE)).toHaveFocus();
    one.unmount();
    await openEnded({ ...batch, status: "Partial", connections: { from: workmail, to: m365 } }, stored(gone, {}, refused));
    await press("Run a second pass");
    await waitFor(() => expect(field(SOURCE)).toHaveFocus());
    expect(screen.getByText(/can no longer be used/)).toHaveTextContent(
      "The sign-in of 1 mailbox was refused. The password of 1 mailbox can no longer be used. Enter it again to start. The mailbox passwords are those of the old mailboxes.",
    );
  });

  it("starts at once when the fresh read finds nothing to ask for", async () => {
    let isStored = false;
    const { sent, step } = await openEnded({ ...batch, connections: { from: workmail, to: m365 } }, {
      ...stored(refused, {}), "GET /mailboxes": (save) => stored(isStored ? {} : refused, {})!["GET /mailboxes"](save),
    });
    isStored = true;
    await press("Run a second pass");
    await waitFor(() => expect(step()).toBe("run"));
    expect(sent()).toEqual([["POST /rerun", undefined]]);
  });

  it("says at each refused secret of a batch for which side it is", async () => {
    const same = { ...workmail, settings: { ...workmail.settings } };
    await openEnded({ ...batch, status: "Partial", connections: { from: same, to: same } }, stored(refused, {}, refused));
    await press("Run a second pass");
    await waitFor(() => expect(screen.getAllByLabelText(SOURCE)).toHaveLength(2));
    const [old, other] = screen.getAllByLabelText(SOURCE);
    expect(old).toHaveAccessibleDescription(/ For the old mailbox\.$/);
    expect(other).toHaveAccessibleDescription(/ For the new mailboxes\.$/);
  });
});
