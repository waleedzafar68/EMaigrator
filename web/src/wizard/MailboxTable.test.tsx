import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { MailboxProgress } from "../api/types";
import { aMailbox, aMigration } from "../test/fixtures";
import { authFailed } from "../test/wizard";
import { MailboxTable, RowLink } from "./MailboxTable";

const job = aMigration({ status: "Running", isBatch: true });
const user = (n: number, change?: Partial<MailboxProgress>) =>
  aMailbox({ id: `b${n}`, source: `user${n}@old.com`, dest: `user${n}@new.com`, status: "Completed", ...change });
const users = (count: number, change: Record<number, Partial<MailboxProgress>> = {}) =>
  Array.from({ length: count }, (_, i) => user(i + 1, change[i + 1]));
/** Below each stands where it goes. */
const sources = () => screen.getAllByRole("rowheader").map((head) => head.firstElementChild!.textContent);
const until = "2999-01-01T00:00:00Z";
const search = () => screen.getByLabelText("Search mailboxes");

describe("MailboxTable", () => {
  it("f8_failed_mailbox_is_first_in_a_grid_of_40", async () => {
    render(<MailboxTable job={job} mailboxes={users(40, { 27: { status: "Failed" }, 5: { status: "Running", throttledUntil: until } })} />);
    expect(sources().slice(0, 2)).toEqual(["user27@old.com", "user5@old.com"]);
    expect(sources()).toHaveLength(40);
    await userEvent.selectOptions(screen.getByLabelText("Status"), "Failed");
    expect(sources()).toEqual(["user27@old.com"]);
    expect(screen.getByRole("status")).toHaveTextContent("1 of 40 mailboxes");
    await userEvent.selectOptions(screen.getByLabelText("Status"), "");
    await userEvent.type(search(), " USER31");
    expect(sources()).toEqual(["user31@old.com"]);
    await userEvent.clear(search());
    await userEvent.type(search(), "nobody");
    expect(screen.queryAllByRole("rowheader")).toHaveLength(0);
    expect(screen.getByRole("status")).toHaveTextContent("0 of 40 mailboxes");
  });

  it("renders 200 of 1,000 rows, and 200 more with each press", async () => {
    render(<MailboxTable job={job} mailboxes={users(1000)} />);
    expect(sources()).toHaveLength(200);
    await userEvent.click(screen.getByRole("button", { name: "Show more" }));
    expect(sources()).toHaveLength(400);
    // The button is still there and keeps the focus.
    expect(screen.getByRole("button", { name: "Show more" })).toHaveFocus();
    // The filter looks at all of them.
    await userEvent.type(search(), "user999@");
    expect(sources()).toEqual(["user999@old.com"]);
    expect(screen.queryByRole("button", { name: "Show more" })).not.toBeInTheDocument();
  });

  it("puts what needs a person first, then what works, then what has ended", () => {
    const states: Partial<MailboxProgress>[] = [
      { status: "Cancelled" }, { status: "Completed" }, { status: "Pending" }, { status: "Running" }, { status: "Running", throttledUntil: until },
      { status: "Partial" }, { status: "Failed" }, { status: "Failed", source: "B@old.com" }, { status: "Failed", source: "a@old.com" },
    ];
    render(<MailboxTable job={job} mailboxes={states.map((state, i) => user(i + 1, state))} />);
    expect(sources()).toEqual([
      "a@old.com", "B@old.com", "user7@old.com", "user6@old.com", "user5@old.com", "user4@old.com", "user3@old.com", "user2@old.com", "user1@old.com",
    ]);
    // A short list needs no search.
    expect(screen.queryByLabelText("Search mailboxes")).not.toBeInTheDocument();
  });

  it("leads to a row that the filter hides or that is not drawn yet", async () => {
    render(<><RowLink id="b1000">the row</RowLink><MailboxTable job={job} mailboxes={users(1000)} /></>);
    const row = () => screen.queryByRole("rowheader", { name: "user1000@old.com to user1000@new.com" })?.closest("tr");
    await userEvent.type(search(), "user7@");
    await userEvent.click(screen.getByRole("link", { name: "the row" }));
    expect(row()).toHaveFocus();
    expect(search()).toHaveValue("");
  });

  it("names the states as the rows do", () => {
    render(<MailboxTable job={job} mailboxes={users(12, { 1: { status: "Pending" }, 2: { status: "Partial" } })} />);
    const options = within(screen.getByLabelText("Status")).getAllByRole("option").map((option) => option.textContent);
    expect(options).toEqual(["All (12)", "Needs your attention (1)", "Not started (1)", "Finished (10)"]);
  });

  it("goes to the first new row when the last part is shown, without a jump", async () => {
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    render(<MailboxTable job={job} mailboxes={users(201)} />);
    const last = "user9@old.com"; // in the order of the names
    expect(sources()).not.toContain(last);
    await userEvent.click(screen.getByRole("button", { name: "Show more" }));
    const row = screen.getByRole("rowheader", { name: /^user9@old\.com/ }).closest("tr");
    expect(row).toHaveFocus();
    expect(focus).toHaveBeenLastCalledWith({ preventScroll: true });
    expect(screen.queryByRole("button", { name: "Show more" })).not.toBeInTheDocument();
    focus.mockRestore();
  });

  it("finds a mailbox by its destination too, which stands below its source", async () => {
    render(<MailboxTable job={job} mailboxes={users(12, { 4: { dest: "shared@new.com" } })} />);
    await userEvent.type(search(), "shared@");
    expect(screen.getAllByRole("rowheader").map((head) => head.textContent)).toEqual(["user4@old.comto shared@new.com"]);
  });

  it("says what to do once, with the guide, when all failed mailboxes have one reason", () => {
    const bad = (error = authFailed) => ({ status: "Failed" as const, error });
    const links = () => screen.getAllByRole("link").map((link) => link.textContent);
    const { rerender } = render(<MailboxTable job={job} mailboxes={users(3, { 1: bad(), 2: bad() })} />);
    expect(links()).toEqual(["Read the guide for the failed mailboxes (new tab)"]);
    expect(screen.getByRole("link").compareDocumentPosition(screen.getByRole("table"))).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    const table = screen.getByRole("table");
    expect(within(table).getAllByText(authFailed.diagnosis)).toHaveLength(2); // and nothing after it
    expect(screen.getByText(`All failed mailboxes: ${authFailed.suggestion}`).compareDocumentPosition(table)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    rerender(<MailboxTable job={job} mailboxes={users(3, { 1: bad() })} />);
    expect(links()).toEqual(["Read the guide (new tab)"]);
    expect(screen.queryByText(/^All failed mailboxes/)).not.toBeInTheDocument();
    expect(within(table).getByText(`${authFailed.diagnosis} ${authFailed.suggestion}`)).toBeInTheDocument();
    rerender(<MailboxTable job={job} mailboxes={users(3, { 1: bad(), 2: bad({ ...authFailed, code: "OTHER" }) })} />);
    expect(links()).toEqual(["Read the guide (new tab)", "Read the guide (new tab)"]);
    expect(within(table).getAllByText(`${authFailed.diagnosis} ${authFailed.suggestion}`)).toHaveLength(2);
  });

  it("counts only the failed mailboxes for the line above, and leaves the advice at the others", () => {
    const bad = { status: "Failed" as const, error: authFailed };
    const short = { ...authFailed, code: "SOURCE_CHANGED", diagnosis: "New mail arrived.", suggestion: "Run it again." };
    render(<MailboxTable job={job} mailboxes={users(3, { 1: bad, 2: bad, 3: { status: "Partial", error: short } })} />);
    expect(screen.getByText(`All failed mailboxes: ${authFailed.suggestion}`)).toBeInTheDocument();
    const partial = within(screen.getByRole("row", { name: /user3@old\.com/ }));
    expect(partial.getByText("New mail arrived. Run it again.")).toBeInTheDocument();
    expect(partial.getByRole("link", { name: /^Read the guide/ })).toBeInTheDocument();
  });

  it("leaves what to do to the box at the top when the whole run has failed for one reason", () => {
    const bad = { status: "Failed" as const, error: authFailed };
    render(<MailboxTable job={{ ...job, status: "Failed" }} mailboxes={users(2, { 1: bad, 2: bad })} />);
    expect(screen.queryByText(/^All failed mailboxes/)).not.toBeInTheDocument();
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
    expect(screen.getAllByText(authFailed.diagnosis)).toHaveLength(2);
  });

  it("says no number of failed messages for a mailbox that was never counted", () => {
    render(<MailboxTable job={job} mailboxes={[
      user(1, { status: "Failed", total: 0 }), user(2, { status: "Failed", total: 0, failed: 3 }), user(3, { status: "Failed", failed: 0 }),
    ]} />);
    expect(screen.getAllByRole("row").slice(1).map((row) => within(row).getAllByRole("cell")[2].textContent)).toEqual(["–", "3", "0"]);
  });

  it("says which mailbox a folder is in: at work the old one, after a refusal the new one", () => {
    const folder = { currentFolder: ["Projects", "2024"] };
    render(<MailboxTable job={job} mailboxes={[user(1, { status: "Failed", ...folder }), user(2, { status: "Running", ...folder })]} />);
    expect(screen.getAllByText(/^Folder/).map((line) => line.textContent)).toEqual(["Folder in the new mailbox: Projects › 2024", "Folder: Projects › 2024"]);
  });

  it("says that messages of a mailbox failed, and when to look at them", () => {
    const boxes = [user(1, { status: "Partial", failed: 2 }), user(2, { status: "Partial" }), user(3)];
    const cells = () => screen.getAllByRole("row").slice(1).map((row) => within(row).getAllByRole("cell")[0].textContent);
    const { rerender } = render(<MailboxTable job={job} mailboxes={boxes} />);
    expect(cells()).toEqual([
      expect.stringMatching(/^Needs your attention.*Some messages failed\. The results show why when this run has ended\.$/),
      expect.stringMatching(/^Needs your attention.*Some mail may be missing\. The results show why when this run has ended\.$/),
      expect.not.stringContaining("The results show"),
    ]);
    rerender(<MailboxTable job={{ ...job, status: "Partial" }} mailboxes={boxes} />);
    expect(cells().join()).not.toContain("The results show");
  });
});
