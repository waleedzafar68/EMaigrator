import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { MailboxProgress } from "../api/types";
import { aMailbox, aMigration } from "../test/fixtures";
import { MailboxTable, RowLink } from "./MailboxTable";

const job = aMigration({ status: "Running", isBatch: true });
const user = (n: number, change?: Partial<MailboxProgress>) =>
  aMailbox({ id: `b${n}`, source: `user${n}@old.com`, dest: `user${n}@new.com`, status: "Completed", ...change });
const users = (count: number, change: Record<number, Partial<MailboxProgress>> = {}) =>
  Array.from({ length: count }, (_, i) => user(i + 1, change[i + 1]));
const sources = () => screen.getAllByRole("rowheader").map((head) => head.textContent);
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
    const row = () => screen.queryByRole("rowheader", { name: "user1000@old.com" })?.closest("tr");
    await userEvent.type(search(), "user7@");
    await userEvent.click(screen.getByRole("link", { name: "the row" }));
    expect(row()).toHaveFocus();
    expect(search()).toHaveValue("");
  });

  it("names the states as the rows do", () => {
    render(<MailboxTable job={job} mailboxes={users(12, { 1: { status: "Pending" }, 2: { status: "Partial" } })} />);
    const options = within(screen.getByLabelText("Status")).getAllByRole("option").map((option) => option.textContent);
    expect(options).toEqual(["All (12)", "Needs your decision (1)", "Not started (1)", "Complete (10)"]);
  });
});
