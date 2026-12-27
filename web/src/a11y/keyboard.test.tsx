import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Migration, Progress, StreamEvents } from "../api/types";
import { json } from "../test/app";
import { FakeEventSource, fakeEventSource } from "../test/fakeEventSource";
import { aMailbox, aMigration, aProgress } from "../test/fixtures";
import { openStep, ready } from "../test/wizard";

describe("keyboard nav in the wizard", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("starts at the heading of the step, so that Tab leads to its first field", async () => {
    await openStep("from-to", {});
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
    await userEvent.tab();
    expect(screen.getAllByRole("radio")[0]).toHaveFocus();
  });

  it("has the name of the step in the title of the tab", async () => {
    const page = await openStep("from-to", ready);
    expect(document.title).toBe("Providers - EMaigrator");
    await userEvent.click(screen.getByRole("link", { name: "Source" }));
    await screen.findByLabelText("Password");
    expect(document.title).toBe("Source - EMaigrator");
    await userEvent.click(screen.getByRole("link", { name: "Migrations" }));
    await waitFor(() => expect(page.step()).toBe("/"));
    expect(document.title).toBe("Migrations - EMaigrator");
  });
});

describe("the run page by keyboard and by ear", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  const { id } = aMigration();
  const QUESTION = "Cancel this run? Mail already copied stays. The rest is not copied.";

  async function openRun(job: Partial<Migration> = {}) {
    const [stream] = [fakeEventSource()];
    const page = await openStep("run", { ...ready, status: "Running", progress: aProgress(), ...job }, {
      "GET /mailboxes": () => json(200, [aMailbox({ currentFolder: ["Inbox"] }), aMailbox({ id: "b2", source: "b@old.com", status: "Failed" })]),
      "POST /pause": (save) => save({ status: "Paused" }),
      "POST /resume": (save) => save({ status: "Running" }),
      "POST /cancel": (save) => save({ cancelling: true }),
    });
    await screen.findByRole("table");
    const send = <K extends keyof StreamEvents>(name: K, data: StreamEvents[K]) => act(() => stream[0].send(name, data));
    return {
      ...page, stream: stream[0], send,
      progress: (progress: Partial<Progress>) =>
        send("progress", { migrationId: id, mode: "migrate", cancelling: false, mailbox: null, progress: aProgress(progress) }),
      status: (status: Migration["status"]) => send("status", { migrationId: id, status }),
      snapshot: () => send("snapshot", { migrations: [{ id, status: "Running", mode: "migrate", cancelling: false, progress: aProgress() }] }),
    };
  }
  const button = (name: string) => screen.getByRole("button", { name });
  const heading = () => screen.getByRole("heading", { level: 2 });

  it("speaks with one voice: a new status, the connection, and each full 10 percent", async () => {
    const page = await openRun();
    expect(page.container.querySelectorAll("[role=status], [role=alert], [role=log], [aria-live]")).toHaveLength(1);
    const voice = screen.getByRole("status");
    const said: string[] = [];
    const watch = new MutationObserver(() => said.push(voice.textContent!));
    watch.observe(voice, { childList: true, characterData: true, subtree: true });
    const heard = async () => { await act(async () => {}); return said.splice(0); };

    page.snapshot();
    for (const migrated of [5, 5, 5]) page.progress({ migrated, msgPerMin: Math.random() });
    expect(await heard()).toEqual([]);
    page.progress({ migrated: 6 });
    expect(await heard()).toEqual(["Copying your mail. 30 percent."]);
    page.progress({ total: 1000, migrated: 399 });
    expect(await heard()).toEqual([]);
    act(() => page.stream.fail(FakeEventSource.CONNECTING));
    expect(await heard()).toEqual(["This page lost its connection to EMaigrator and is trying again. The status and the numbers may be out of date."]);
    act(() => page.stream.fail(FakeEventSource.CONNECTING));
    expect(await heard()).toEqual([]);
    page.snapshot();
    expect(await heard()).toEqual(["The connection is back. Copying your mail. 20 percent."]);
    page.progress({ migrated: 6 });
    expect(await heard()).toEqual(["Copying your mail. 30 percent."]);
    page.save({ status: "Completed" });
    page.status("Completed");
    expect(await heard()).toEqual(["Copy complete."]);
    watch.disconnect();
  });

  it("has a bar with a name, a value and its words", async () => {
    await openRun();
    const bar = screen.getByRole("progressbar", { name: "Progress" });
    expect(bar).toHaveAttribute("aria-valuenow", "25");
    expect(bar).toHaveAttribute("aria-valuetext", "5 of 20 messages, 25%");
    expect(bar).toHaveClass("border", "border-input"); // its end can be seen, see tokens.test.ts
  });

  it("keeps the focus on the one button for pause and resume", async () => {
    await openRun();
    const pause = button("Pause");
    pause.focus();
    await userEvent.keyboard("{Enter}");
    expect(pause).toHaveTextContent("Resume");
    expect(pause).toHaveFocus();
    await userEvent.keyboard(" ");
    expect(pause).toHaveTextContent("Pause");
    expect(pause).toHaveFocus();
  });

  it("moves the focus from a button that goes away to the heading, and from nowhere else", async () => {
    const page = await openRun();
    button("Pause").focus();
    // As when the person is in another window: the button says goodbye, but keeps the focus of the page.
    button("Pause").dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
    page.status("Completed");
    expect(heading()).toHaveFocus();
    expect(heading()).toHaveTextContent("Copy complete");
    page.unmount();

    for (const elsewhere of [() => screen.getByRole("region", { name: "Mailboxes" }), () => screen.getByRole("link", { name: "New migration" })]) {
      const other = await openRun();
      button("Pause").focus();
      elsewhere().focus();
      other.status("Completed");
      expect(elsewhere()).toHaveFocus();
      other.unmount();
    }
  });

  it("moves the focus to the heading when a new run takes the link to the results away", async () => {
    const page = await openRun({ status: "Completed" });
    screen.getByRole("link", { name: "See the results" }).focus();
    page.status("Running");
    expect(heading()).toHaveFocus();
  });

  it.each(["Enter", "Space"])("asks before it cancels with %s, and a second press cancels nothing", async (key) => {
    const page = await openRun();
    button("Cancel").focus();
    await userEvent.keyboard(`[${key}]`);
    expect(button("Go back")).toHaveFocus();
    expect(button("Go back")).toHaveAccessibleDescription(QUESTION);
    await userEvent.keyboard(`[${key}]`);
    expect(button("Cancel")).toHaveFocus();

    await userEvent.keyboard(`[${key}]{Escape}`);
    expect(button("Cancel")).toHaveFocus();
    await userEvent.keyboard(`[${key}]`);
    await userEvent.tab({ shift: true });
    expect(button("Yes, cancel")).toHaveFocus(); // to look around takes nothing back
    await userEvent.keyboard("{Escape}");
    expect(button("Cancel")).toHaveFocus();
    expect(page.sent()).toEqual([]);

    await userEvent.keyboard(`[${key}]`);
    await userEvent.tab({ shift: true });
    await userEvent.keyboard(`[${key}]`);
    expect(page.sent().map(([call]) => call)).toEqual(["POST /cancel"]);
    await waitFor(() => expect(heading()).toHaveFocus());
    expect(screen.getByRole("status")).toHaveTextContent("Messages being copied now are finished first. Then the run stops.");
  });

  it("keeps the focus in the question when the rest of a double click lands on its text", async () => {
    await openRun();
    await userEvent.click(button("Cancel"));
    expect(fireEvent.mouseDown(screen.getByText(QUESTION), { detail: 2 })).toBe(false);
    expect(fireEvent.mouseDown(screen.getByText(QUESTION), { detail: 1 })).toBe(true); // the text can be selected
  });

  it("moves the focus also where a click gives none", async () => {
    await openRun();
    act(() => button("Cancel").click());
    expect(button("Go back")).toHaveFocus();
    act(() => (document.activeElement as HTMLElement).blur());
    act(() => button("Go back").click());
    expect(button("Cancel")).toHaveFocus();
  });

  it("has a table that can be read and scrolled without a mouse", async () => {
    await openRun();
    const region = screen.getByRole("region", { name: "Mailboxes" });
    expect(region).toHaveAttribute("tabindex", "0");
    expect(region).toHaveClass("overflow-x-auto");
    const table = within(region).getByRole("table", { name: "Mailboxes" });
    const heads = within(table).getAllByRole("columnheader");
    expect(heads.map((head) => head.textContent)).toEqual(["Source", "Status", "Messages", "Failed messages", "Folder", "Destination"]);
    for (const head of heads) expect(head).toHaveAttribute("scope", "col");
    expect(within(table).getAllByRole("rowheader").map((head) => [head.textContent, head.getAttribute("scope")]))
      .toEqual([["b@old.com", "row"], ["a@old.com", "row"]]);
    expect(within(table).getByText("Failed", { selector: "td *" })).toBeInTheDocument();
  });

  it("does not let the bar slide with reduced motion", () => {
    const css = readFileSync(resolve(__dirname, "../styles/tokens.css"), "utf8");
    expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\) \{\s*\*, \*::before, \*::after \{[^}]*transition-duration: 0\.001ms !important/);
  });
});
