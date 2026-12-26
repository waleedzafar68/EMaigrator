import { act, screen, waitFor, within } from "@testing-library/react";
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
  const SURE = "Really cancel? Copied mail stays.";

  async function openRun(job: Partial<Migration> = {}) {
    const [stream] = [fakeEventSource()];
    const page = await openStep("run", { ...ready, status: "Running", progress: aProgress(), ...job }, {
      "GET /mailboxes": () => json(200, [aMailbox(), aMailbox({ id: "b2", source: "b@old.com", status: "Failed" })]),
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
    expect(await heard()).toEqual(["Connection lost. Showing the last known numbers."]);
    act(() => page.stream.fail(FakeEventSource.CONNECTING));
    expect(await heard()).toEqual([]);
    page.snapshot();
    expect(await heard()).toEqual(["The connection is back. Copying your mail. 20 percent."]);
    page.progress({ migrated: 6 });
    expect(await heard()).toEqual(["Copying your mail. 30 percent."]);
    page.status("Completed");
    expect(await heard()).toEqual(["Copy complete."]);
    watch.disconnect();
  });

  it("has a bar with a name, a value and its words", async () => {
    await openRun();
    const bar = screen.getByRole("progressbar", { name: "Progress" });
    expect(bar).toHaveAttribute("aria-valuenow", "25");
    expect(bar).toHaveAttribute("aria-valuetext", "5 of 20 messages, 25 percent");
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

    const other = await openRun();
    const table = screen.getByRole("region", { name: "Mailboxes" });
    button("Pause").focus();
    table.focus();
    other.status("Completed");
    expect(table).toHaveFocus();
  });

  it.each(["Enter", "Space"])("cancels in two steps with %s, and says so", async (key) => {
    const page = await openRun();
    const cancel = button("Cancel");
    cancel.focus();
    await userEvent.keyboard(`[${key}]`);
    expect(cancel).toHaveTextContent(SURE);
    expect(screen.getByRole("status")).toHaveTextContent(SURE);
    await userEvent.keyboard("{Escape}");
    expect(cancel).toHaveTextContent(/^Cancel$/);
    expect(screen.getByRole("status")).not.toHaveTextContent(SURE);
    expect(cancel).toHaveFocus();

    await userEvent.keyboard(`[${key}]`);
    await userEvent.tab();
    expect(cancel).toHaveTextContent(/^Cancel$/);

    cancel.focus();
    await userEvent.keyboard(`[${key}][${key}]`);
    expect(page.sent().map(([call]) => call)).toEqual(["POST /cancel"]);
    await waitFor(() => expect(heading()).toHaveFocus());
    expect(screen.getByRole("status")).toHaveTextContent("Cancelling. Mail in progress ends first.");
  });

  it("takes the first press back also where a click gives no focus", async () => {
    await openRun();
    const cancel = button("Cancel");
    act(() => cancel.click());
    expect(cancel).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    expect(cancel).toHaveTextContent(/^Cancel$/);
  });

  it("has a table that can be read and scrolled without a mouse", async () => {
    await openRun();
    const region = screen.getByRole("region", { name: "Mailboxes" });
    expect(region).toHaveAttribute("tabindex", "0");
    expect(region).toHaveClass("overflow-x-auto");
    const table = within(region).getByRole("table", { name: "Mailboxes" });
    const heads = within(table).getAllByRole("columnheader");
    expect(heads.map((head) => head.textContent)).toEqual(["Source", "Status", "Messages", "Failed", "Folder", "Destination"]);
    for (const head of heads) expect(head).toHaveAttribute("scope", "col");
    expect(within(table).getAllByRole("rowheader").map((head) => [head.textContent, head.getAttribute("scope")]))
      .toEqual([["a@old.com", "row"], ["b@old.com", "row"]]);
    expect(within(table).getByText("Failed", { selector: "td *" })).toBeInTheDocument();
  });

  it("does not let the bar slide with reduced motion", () => {
    const css = readFileSync(resolve(__dirname, "../styles/tokens.css"), "utf8");
    expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\) \{\s*\*, \*::before, \*::after \{[^}]*transition-duration: 0\.001ms !important/);
  });
});
