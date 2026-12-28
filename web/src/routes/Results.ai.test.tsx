import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AiExplanation, MailboxProgress, Migration, Results } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aFolder, aMailbox, aMigration, anExplained, aProgress, someResults } from "../test/fixtures";
import { openStep, ready } from "../test/wizard";

const LABEL = "Suggestion from a local AI model. Not checked. It changes nothing.";
const NONE = "The model gave no usable answer.";
const ASK = "Ask the local AI";
const START = "2026-12-27T10:00:00Z";
const answer = (change?: Partial<AiExplanation>) =>
  json(200, { ok: true, cause: "The item was not saved.", advice: "Run the job again.", model: "granite4.2:3b", ...change });
const failure = (code: string, detail: string) => ({ error: anExplained({ code, detail, diagnosis: `About ${detail}` }), count: 1 });
const unknown = failure("UNKNOWN_ERROR", "graph:unknown");

const ended: Partial<Migration> = { ...ready, status: "Partial", startedAt: START, finishedAt: "2026-12-27T10:12:34Z" };
const aBox = (change?: Partial<MailboxProgress>) =>
  aMailbox({ status: "Partial", startedAt: START, finishedAt: ended.finishedAt, error: anExplained({ code: "IMAP_COMMAND_REFUSED", detail: "imap:command-ok", diagnosis: "About the mailbox" }), ...change });

async function openResults(
  results: Partial<Results>, explain: () => Response | Promise<Response> = answer,
  { job = {}, boxes = [aBox()], getJob }: { job?: Partial<Migration>; boxes?: MailboxProgress[]; getJob?: () => Response | Promise<Response> } = {},
) {
  const streams = fakeEventSource();
  const page = await openStep("results", { ...ended, ...job }, {
    "GET /mailboxes": () => json(200, boxes),
    "GET /results": () => json(200, someResults({ matched: false, aiHelp: true, failures: [unknown], ...results })),
    "GET /audit": () => json(200, { items: [], nextAfter: null }),
    "POST /explain": explain,
    ...(getJob ? { "GET ": getJob } : {}),
  });
  await screen.findByText(/^Ended on/);
  return {
    ...page,
    /** What a stream sends when its line is back. The result is in doubt until the job is read. */
    snapshot: () => act(() => streams.at(-1)!.send("snapshot", { migrations: [{ id: aMigration().id, status: "Partial", mode: "migrate", cancelling: false, progress: aProgress() }] })),
  };
}

/** The box that says this. */
const box = (text: string | RegExp) => screen.getAllByText(text).at(-1)!.parentElement!;
const asks = (text: string | RegExp) => within(box(text)).queryByRole("button", { name: ASK });

describe("AskLocalAi", () => {
  beforeEach(() => { vi.spyOn(window, "scrollTo").mockImplementation(() => {}); });
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  it("f20 shows the label above the answer", async () => {
    const page = await openResults({
      failures: [
        unknown, failure("GRAPH_REQUEST_REFUSED", "graph:400:ErrorItemSave"), failure("GMAIL_REQUEST_REFUSED", "gmail:400:invalidArgument"),
        failure("IMAP_COMMAND_REFUSED", "imap:command-no"), failure("GRAPH_ACCESS_DENIED", "graph:403:ErrorAccessDenied"),
        failure("GRAPH_REQUEST_REFUSED", "graph:400:user_example.com"),
      ],
      folders: [aFolder({ sourceCount: null, destFound: null, destMissing: null, error: anExplained({ code: "IMAP_COMMAND_REFUSED", detail: "imap:command-no", diagnosis: "About the folder" }) })],
    });
    for (const text of [/About graph:unknown/, /About graph:400:ErrorItemSave/, /About gmail:400/, /1 message with this problem: About imap:command-no/, "About the folder", "About the mailbox"]) {
      expect(asks(text), String(text)).toBeInTheDocument();
    }
    expect(asks(/About graph:403/)).toBeNull();
    expect(asks(/user_example/)).toBeNull(); // the server refuses it
    expect(document.body).not.toHaveTextContent(LABEL);

    await userEvent.click(asks(/About graph:400:ErrorItemSave/)!);
    const label = await screen.findByText(LABEL);
    expect(page.sent()).toEqual([["POST /explain", { code: "graph:400:ErrorItemSave" }]]);
    const said = label.closest<HTMLElement>("[role=status]")!;
    expect([...said.children].map((line) => line.textContent)).toEqual([LABEL, "The item was not saved.", "Run the job again."]);
    expect(box(/About graph:400:ErrorItemSave/)).toContainElement(said);
  });

  it("has no new element without the setting", async () => {
    await openResults({ aiHelp: false });
    expect(screen.queryByRole("button", { name: ASK })).toBeNull();
    expect(within(box(/About graph:unknown/)).queryByRole("status")).toBeNull();
  });

  it("shows the answer as text", async () => {
    const html = "<img src=x onerror=alert(1)>";
    await openResults({}, () => answer({ cause: html, advice: html }));
    await userEvent.click(asks(/About graph:unknown/)!);
    expect(await screen.findAllByText(html)).toHaveLength(2);
    expect(document.querySelector("img[src=x]")).toBeNull();
  });

  it("asks once while it waits, and says so", async () => {
    let end: (answer: Response) => void = () => {};
    const page = await openResults({}, () => new Promise((resolve) => { end = resolve; }));
    const button = asks(/About graph:unknown/)!;
    await userEvent.click(button);
    expect(button).toHaveTextContent("Asking the local AI…");
    expect(button).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(button);
    expect(page.sent()).toHaveLength(1);
    end(answer({ ok: false, cause: null, advice: null }));
    expect(await screen.findByText(NONE)).toHaveAttribute("role", "status");
    expect(document.body).not.toHaveTextContent(LABEL);
    expect(button).toHaveTextContent(ASK);
    expect(button).toHaveFocus();
  });

  it("an old answer goes when the next question ends in an error", async () => {
    let isBroken = false;
    await openResults({}, () => (isBroken ? refusal(500, "INTERNAL", "Something went wrong on the server.") : answer()));
    await userEvent.click(asks(/About graph:unknown/)!);
    await screen.findByText(LABEL);
    isBroken = true;
    await userEvent.click(asks(/About graph:unknown/)!);
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    await waitFor(() => expect(document.body).not.toHaveTextContent(LABEL));
  });

  it("stands below the advice and the guide of the program, and only on the screen", async () => {
    const helpUrl = "https://emaigrator.com/docs/troubleshooting/known-issues/";
    await openResults({ failures: [{ error: anExplained({ code: "GRAPH_REQUEST_REFUSED", detail: "graph:400", diagnosis: "Refused.", suggestion: "Run again.", helpUrl }), count: 2 }] });
    const row = screen.getByText("2 messages with this problem: Refused.").parentElement!;
    const button = within(row).getByRole("button", { name: ASK });
    await userEvent.click(button);
    await within(row).findByText(LABEL);
    expect(row).toHaveTextContent(`2 messages with this problem: Refused.Run again.Read the guide (new tab)${ASK}${LABEL}The item was not saved.Run the job again.Technical details`);
    // Paper and the PDF of the browser are kept as a proof, and a guess is none.
    const part = button.closest(".print\\:hidden:not(button)");
    expect(part).toContainElement(within(row).getByText(LABEL));
    expect(part).not.toContainElement(within(row).getByText("Run again."));
  });

  describe("the same code in ten mailboxes", () => {
    const refused = anExplained({ code: "IMAP_COMMAND_REFUSED", detail: "imap:command-no", diagnosis: "About the folder" });
    const ids = Array.from({ length: 10 }, (_, i) => `b${i}`);
    const ten = {
      job: { isBatch: true, mailboxCount: 10 },
      boxes: ids.map((id) => aBox({ id, source: `${id}@old.com`, dest: `${id}@new.com`, error: null })),
    };
    const folders = ids.map((mailboxId) => aFolder({ mailboxId, sourceCount: null, destFound: null, destMissing: null, error: refused }));
    /** Of the wide table, in its order. */
    const cells = () => screen.getAllByText("About the folder").map((text) => text.closest("td")).filter((cell) => cell !== null);
    const press = (row: number) => userEvent.click(within(cells()[row]!).getByRole("button", { name: /local AI/ }));

    it("is one question, and only the rows that asked have the answer", async () => {
      let end: () => void = () => {};
      const page = await openResults({ failures: [], folders }, () => new Promise((resolve) => { end = () => resolve(answer()); }), ten);
      expect(cells()).toHaveLength(10);
      await press(0);
      await press(1); // it waits for the same answer
      act(() => end());
      await waitFor(() => expect(within(cells()[1]!).getByText(LABEL)).toBeInTheDocument());
      await press(9);
      expect(await within(cells()[9]!).findByText(LABEL)).toBeInTheDocument();
      expect(cells().filter((cell) => within(cell).queryByText(LABEL))).toHaveLength(3);
      expect(page.sent()).toEqual([["POST /explain", { code: "imap:command-no" }]]);
      // In a row that has its answer the button asks anew.
      await press(9);
      expect(page.sent()).toHaveLength(2);
    });

    it.each([
      ["no usable answer", () => answer({ ok: false, cause: null, advice: null }), NONE],
      ["an error", () => refusal(500, "INTERNAL", "Something went wrong on the server."), "Something went wrong on the server."],
    ])("does not hand on %s", async (_, bad, text) => {
      let isBad = true;
      const page = await openResults({ failures: [], folders }, () => (isBad ? bad() : answer()), ten);
      await press(0);
      expect(await within(cells()[0]!).findByText(text)).toBeInTheDocument();
      isBad = false;
      await press(1);
      expect(await within(cells()[1]!).findByText(LABEL)).toBeInTheDocument();
      expect(page.sent()).toHaveLength(2);
    });
  });

  it("gives no advice after the deletion, because the job cannot run again", async () => {
    // The deletion leaves only the codes of the mailboxes.
    await openResults({ matched: null, failures: [], folders: [] }, answer, { job: { dataDeletedAt: "2026-12-27T12:00:00Z" } });
    expect(screen.getAllByRole("button", { name: ASK })).toHaveLength(1);
    await userEvent.click(asks("About the mailbox")!);
    const said = (await screen.findByText(LABEL)).parentElement!;
    expect([...said.children].map((line) => line.textContent)).toEqual([LABEL, "The item was not saved."]);
  });

  it("keeps an answer that comes while the result is in doubt, and gives the focus back", async () => {
    const read: (() => void)[] = [];
    let isSlow = false;
    let end: () => void = () => {};
    const job = () => json(200, aMigration(ended));
    const page = await openResults({}, () => new Promise((resolve) => { end = () => resolve(answer()); }), {
      getJob: () => (isSlow ? new Promise((resolve) => { read.push(() => resolve(job())); }) : job()),
    });
    const button = asks(/About graph:unknown/)!;
    await userEvent.click(button);
    isSlow = true;
    page.snapshot();
    await waitFor(() => expect(read).not.toHaveLength(0));
    expect(button.closest("[inert]")).not.toBeNull();
    act(() => end());
    const label = await screen.findByText(LABEL);
    expect(label).not.toBeVisible();
    isSlow = false;
    act(() => read.forEach((give) => give()));
    await waitFor(() => expect(label).toBeVisible());
    expect(button).toHaveFocus();
    expect(button).toHaveTextContent(ASK);
  });
});
