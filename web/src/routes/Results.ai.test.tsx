import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AiExplanation, Results } from "../api/types";
import { json, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aFolder, aMailbox, anExplained, someResults } from "../test/fixtures";
import { openStep, ready } from "../test/wizard";

const LABEL = "Suggestion from a local AI model. Not checked. It changes nothing.";
const NONE = "The model gave no usable answer.";
const ASK = "Ask the local AI";
const START = "2026-12-27T10:00:00Z";
const answer = (change?: Partial<AiExplanation>) =>
  json(200, { ok: true, cause: "The item was not saved.", advice: "Run the job again.", model: "granite4.2:3b", ...change });
const failure = (code: string, detail: string) => ({ error: anExplained({ code, detail, diagnosis: `About ${detail}` }), count: 1 });
const unknown = failure("UNKNOWN_ERROR", "graph:unknown");

async function openResults(results: Partial<Results>, explain: () => Response | Promise<Response> = answer) {
  fakeEventSource();
  const page = await openStep("results", { ...ready, status: "Partial", startedAt: START, finishedAt: "2026-12-27T10:12:34Z" }, {
    "GET /mailboxes": () => json(200, [aMailbox({ status: "Partial", startedAt: START, error: anExplained({ code: "IMAP_COMMAND_REFUSED", detail: "imap:command-ok", diagnosis: "About the mailbox" }) })]),
    "GET /results": () => json(200, someResults({ matched: false, aiHelp: true, failures: [unknown], ...results })),
    "GET /audit": () => json(200, { items: [], nextAfter: null }),
    "POST /explain": explain,
  });
  await screen.findByRole("heading", { name: "Message log" });
  return page;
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
});
