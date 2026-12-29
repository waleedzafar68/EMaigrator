import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AiExplanation, MailboxProgress, Migration, Results } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aFolder, aMailbox, aMigration, anExplained, aProgress, someResults } from "../test/fixtures";
import { openStep, ready } from "../test/wizard";

const LABEL = "This is a guess by an AI model. It can be wrong.";
const CARE = "Do not delete, move or change mail because of it.";
const LOADING = "Perhaps the local AI was still starting. Then it can help to ask again in two minutes.";
const NONE = `The local AI gave no usable answer. Follow the advice above. ${LOADING}`;
const EARLIER = "The local AI gave no usable answer this time. This is its earlier answer:";
const WAIT = "This can take up to a minute. The answer appears here. The question changes nothing in your mailboxes.";
const WAIT_AGAIN = "This can take up to a minute. A new answer replaces the one below. The question changes nothing in your mailboxes.";
const ASK = "Ask the local AI";
const AGAIN = "Ask again";
/** All that the page says about a code. */
const guess = (code: string, cause = "The item was not saved.") =>
  `${LABEL}${CARE} If it differs from the advice above, follow the advice above.What the error code ${code} could mean:${cause}What you could try:Run the job again.`;
const START = "2026-12-27T10:00:00Z";
const answer = (change?: Partial<AiExplanation>) =>
  json(200, { ok: true, cause: "The item was not saved.", advice: "Run the job again.", model: "granite4.2:3b", ...change });
const none = () => answer({ ok: false, cause: null, advice: null });
const broken = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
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
/** A screen reader reads each of the two regions as a whole: how the question stands, and the guess with its warning. */
const regions = (part: HTMLElement) => [within(part).getByRole("status"), part.querySelector('[aria-live="polite"][aria-atomic="true"]')!];
const said = (part: HTMLElement) => regions(part).map((region) => region.textContent);
const asks = (text: string | RegExp) => within(box(text)).queryByRole("button", { name: ASK });

describe("AskLocalAi", () => {
  beforeEach(() => { vi.spyOn(window, "scrollTo").mockImplementation(() => {}); });
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  it("f20 shows the label above the answer", async () => {
    const page = await openResults({
      failures: [
        unknown, failure("GRAPH_REQUEST_REFUSED", "graph:400:ErrorItemSave"), failure("GMAIL_REQUEST_REFUSED", "gmail:400:invalidArgument"),
        failure("IMAP_COMMAND_REFUSED", "imap:command-no"), failure("GRAPH_ACCESS_DENIED", "graph:403:ErrorAccessDenied"),
        failure("GRAPH_REQUEST_REFUSED", "graph:400:user_example"), failure("GRAPH_REQUEST_REFUSED", "graph:400:example.com"),
      ],
      folders: [aFolder({ sourceCount: null, destFound: null, destMissing: null, error: anExplained({ code: "IMAP_COMMAND_REFUSED", detail: "imap:command-no", diagnosis: "About the folder" }) })],
    });
    for (const text of [/About graph:unknown/, /About graph:400:ErrorItemSave/, /About gmail:400/, /1 message with this problem: About imap:command-no/, "About the folder", "About the mailbox"]) {
      expect(asks(text), String(text)).toBeInTheDocument();
    }
    expect(asks(/About graph:403/)).toBeNull();
    expect(asks(/user_example/)).toBeNull(); // the server refuses both
    expect(asks(/example\.com/)).toBeNull();
    expect(document.body).not.toHaveTextContent(LABEL);

    await userEvent.click(asks(/About graph:400:ErrorItemSave/)!);
    const label = await screen.findByText(LABEL);
    expect(page.sent()).toEqual([["POST /explain", { code: "graph:400:ErrorItemSave" }]]);
    expect(box(/About graph:400:ErrorItemSave/)).toContainElement(label);
    expect(said(box(/About graph:400:ErrorItemSave/))).toEqual(["", guess("graph:400:ErrorItemSave")]);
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

  it("asks once while it waits, and says so in a place that a screen reader knows", async () => {
    let end: (answer: Response) => void = () => {};
    const page = await openResults({}, () => new Promise((resolve) => { end = resolve; }));
    const button = asks(/About graph:unknown/)!;
    const part = box(/About graph:unknown/);
    const before = regions(part);
    for (const region of before) {
      expect(region).toBeEmptyDOMElement();
      expect(region.className).not.toMatch(/hidden/); // it would not exist for a screen reader until there is a text in it
    }
    await userEvent.click(button);
    expect(button).toHaveTextContent("Asking the local AI…");
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(said(part)).toEqual([WAIT, ""]);
    await userEvent.click(button);
    expect(page.sent()).toHaveLength(1);
    end(none());
    await waitFor(() => expect(said(part)).toEqual([NONE, ""]));
    expect(button).toHaveTextContent(ASK);
    expect(button).toHaveFocus();
    expect(regions(part).map((region, i) => region === before[i])).toEqual([true, true]);
  });

  it("keeps the answer until the next question has one", async () => {
    let next: () => Response | Promise<Response> = answer;
    let end: (answer: Response) => void = () => {};
    await openResults({}, () => next());
    const button = asks(/About graph:unknown/)!;
    const part = box(/About graph:unknown/);
    const before = regions(part);
    await userEvent.click(button);
    await waitFor(() => expect(said(part)).toEqual(["", guess("graph:unknown")]));
    expect(regions(part).map((region, i) => region === before[i])).toEqual([true, true]);
    expect(button).toHaveTextContent(AGAIN);
    const first = regions(part)[1]!.firstChild;

    next = () => new Promise((resolve) => { end = resolve; });
    await userEvent.click(button);
    expect(said(part)).toEqual([WAIT_AGAIN, guess("graph:unknown")]);
    end(none());
    await waitFor(() => expect(said(part)).toEqual([EARLIER, guess("graph:unknown")]));

    next = broken;
    await userEvent.click(button);
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(said(part)).toEqual(["", guess("graph:unknown")]);
    expect(regions(part)[1]!.firstChild === first).toBe(true); // nothing new to read

    // A model often says the same again. A screen reader reads it only when something in the region changes.
    next = answer;
    await userEvent.click(button);
    await waitFor(() => expect(regions(part)[1]!.firstChild === first).toBe(false));
    expect(said(part)).toEqual(["", guess("graph:unknown")]);
    expect(regions(part)[1] === before[1]).toBe(true);

    next = () => answer({ cause: "It is too old." });
    await userEvent.click(button);
    await waitFor(() => expect(said(part)).toEqual(["", guess("graph:unknown", "It is too old.")]));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows each answer beside its own code", async () => {
    const end: ((answer: Response) => void)[] = [];
    await openResults({ failures: [unknown, failure("GRAPH_REQUEST_REFUSED", "graph:400:ErrorItemSave"), failure("GMAIL_REQUEST_REFUSED", "gmail:400:badRequest")] }, () => new Promise((resolve) => { end.push(resolve); }));
    const [first, second, third] = [/About graph:unknown/, /About graph:400/, /About gmail:400/].map((text) => box(text));
    await userEvent.click(asks(/About graph:unknown/)!);
    await userEvent.click(asks(/About graph:400/)!);
    end[1]!(answer({ cause: "The second." }));
    end[0]!(answer({ cause: "The first." }));
    await waitFor(() => expect(said(first!)).toEqual(["", guess("graph:unknown", "The first.")]));
    expect(said(second!)).toEqual(["", guess("graph:400:ErrorItemSave", "The second.")]);
    await userEvent.click(asks(/About gmail:400/)!); // nothing that is known fits it
    end[2]!(answer({ cause: "The third." }));
    await waitFor(() => expect(said(third!)).toEqual(["", guess("gmail:400:badRequest", "The third.")]));
  });

  it("reads the job again when the server does not know the code any more", async () => {
    let isDeleted = false;
    const job = () => json(200, aMigration({ ...ended, dataDeletedAt: isDeleted ? "2026-12-27T12:00:00Z" : null }));
    await openResults({}, () => refusal(404, "NOT_FOUND", "There is nothing at this address."), { getJob: job });
    isDeleted = true; // in another window
    await userEvent.click(asks(/About graph:unknown/)!);
    await waitFor(() => expect(screen.queryByRole("heading", { name: "Why messages failed" })).toBeNull());
  });

  it("stands below the advice and the guide of the program, and only on the screen", async () => {
    const helpUrl = "https://emaigrator.com/docs/troubleshooting/known-issues/";
    await openResults({ failures: [{ error: anExplained({ code: "GRAPH_REQUEST_REFUSED", detail: "graph:400", diagnosis: "Refused.", suggestion: "Run again.", helpUrl }), count: 2 }] });
    const row = screen.getByText("2 messages with this problem: Refused.").parentElement!;
    const button = within(row).getByRole("button", { name: ASK });
    await userEvent.click(button);
    await within(row).findByText(LABEL);
    expect(row).toHaveTextContent(`2 messages with this problem: Refused.Run again.Read the guide (new tab)${AGAIN}${guess("graph:400")}Technical details`);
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
    const press = (row: number) => userEvent.click(within(cells()[row]!).getByRole("button", { name: /local AI|Ask again/ }));
    const both = () => [said(cells()[0]!), said(cells()[1]!)];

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
      ["no usable answer", none, NONE],
      ["an error", broken, "Something went wrong on the server."],
    ])("asks once more for all rows after %s", async (_, bad, text) => {
      let next: () => Response | Promise<Response> = bad;
      let end: () => void = () => {};
      const page = await openResults({ failures: [], folders }, () => next(), ten);
      await press(0);
      expect(await within(cells()[0]!).findByText(text)).toBeInTheDocument();
      await press(1); // what was not usable is not handed on
      expect(await within(cells()[1]!).findByText(text)).toBeInTheDocument();
      expect(page.sent()).toHaveLength(2);
      next = () => new Promise((resolve) => { end = () => resolve(answer()); });
      await press(0);
      await press(1);
      end();
      await waitFor(() => expect(both()).toEqual([["", guess("imap:command-no")], ["", guess("imap:command-no")]]));
      expect(page.sent()).toHaveLength(3);
    });

    it("is one question when two rows ask again, and a good answer stays for the others", async () => {
      let next: () => Response | Promise<Response> = answer;
      let end: () => void = () => {};
      const page = await openResults({ failures: [], folders }, () => next(), ten);
      await press(0);
      await waitFor(() => expect(said(cells()[0]!)).toEqual(["", guess("imap:command-no")]));
      await press(1);
      next = () => new Promise((resolve) => { end = () => resolve(none()); });
      await press(0);
      await press(1);
      end();
      await waitFor(() => expect(both()).toEqual([[EARLIER, guess("imap:command-no")], [EARLIER, guess("imap:command-no")]]));
      await press(2);
      await waitFor(() => expect(said(cells()[2]!)).toEqual(["", guess("imap:command-no")]));
      expect(page.sent()).toHaveLength(2);
    });

    it("has the button on a phone too", async () => {
      await openResults({ failures: [], folders: folders.slice(0, 1) }, answer, ten);
      const narrow = screen.getAllByText("About the folder").map((text) => text.closest("th")).find((cell) => cell !== null)!;
      await userEvent.click(within(narrow).getByRole("button", { name: ASK }));
      await waitFor(() => expect(said(narrow)).toEqual(["", guess("imap:command-no")]));
    });
  });

  it("gives no advice after the deletion, because the job cannot run again", async () => {
    // The deletion leaves only the codes of the mailboxes.
    await openResults({ matched: null, failures: [], folders: [] }, answer, { job: { dataDeletedAt: "2026-12-27T12:00:00Z" } });
    expect(screen.getAllByRole("button", { name: ASK })).toHaveLength(1);
    await userEvent.click(asks("About the mailbox")!);
    await screen.findByText(LABEL);
    expect(said(box("About the mailbox"))).toEqual(["", `${LABEL}${CARE}What the error code imap:command-ok could mean:The item was not saved.`]);
  });

  it("does not name an advice that the page does not have", async () => {
    await openResults({ matched: null, failures: [], folders: [] }, none, { job: { dataDeletedAt: "2026-12-27T12:00:00Z" } });
    await userEvent.click(asks("About the mailbox")!);
    expect(await screen.findByText(`The local AI gave no usable answer. ${LOADING}`)).toBeInTheDocument();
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
    expect(button).toHaveTextContent(AGAIN);
  });
});
