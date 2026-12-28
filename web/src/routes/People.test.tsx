import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Person } from "../api/types";
import { admin, fakeServer, json, open, refusal } from "../test/app";

const link = "https://mail.example.com/register#invite=xyz";
const expiresAt = "2027-01-11T09:00:00Z";

async function make(answer = () => json(201, { link, expiresAt })) {
  // Before the page: it puts a clipboard of its own into the browser.
  const user = userEvent.setup();
  fakeServer({ "GET /auth/me": () => json(200, admin), "POST /auth/invites": answer });
  await open("/people");
  await user.type(screen.getByLabelText("Email"), "second@example.com{Enter}");
  return user;
}

describe("Invite", () => {
  afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

  it("f10_an_admin_makes_an_invite_link", async () => {
    const user = await make();
    const field = await screen.findByLabelText<HTMLInputElement>("Invite link for second@example.com");
    expect(field).toHaveValue(link);
    expect(field).toHaveAttribute("readonly");
    expect(field).toHaveFocus();
    const until = new Date(expiresAt).toLocaleString(undefined, { dateStyle: "long", timeStyle: "short" });
    expect(field).toHaveAccessibleDescription(`Valid until ${until}.`);
    expect(screen.getByText("Copy this link now. It is not shown again.")).toBeVisible();

    const copy = screen.getByRole("button", { name: "Copy link" });
    await user.click(copy);
    expect(await screen.findByText("Copied. Now send it to your colleague.")).toHaveAttribute("role", "status");
    expect(await navigator.clipboard.readText()).toBe(link);

    // A browser has none on a page without https.
    vi.spyOn(navigator, "clipboard", "get").mockReturnValue(undefined as never);
    await user.click(copy);
    expect(await screen.findByText("The link is selected. Copy it (Ctrl+C or Cmd+C).")).toHaveAttribute("role", "status");
    expect(field).toHaveFocus();
    expect([field.selectionStart, field.selectionEnd]).toEqual([0, link.length]);
  });

  it("shows the second link after a second invite, under its own address", async () => {
    const links = [link, link.replace("xyz", "second")];
    const user = await make(() => json(201, { link: links.shift(), expiresAt }));
    await screen.findByLabelText("Invite link for second@example.com");
    await user.clear(screen.getByLabelText("Email"));
    await user.type(screen.getByLabelText("Email"), "third@example.com{Enter}");
    expect(await screen.findByLabelText("Invite link for third@example.com")).toHaveValue(link.replace("xyz", "second"));
    expect(screen.queryByLabelText("Invite link for second@example.com")).not.toBeInTheDocument();
  });

  it.each([
    ["http://localhost:8080", true],
    ["http://127.0.0.1:8080", true],
    ["http://[::1]:8080", true],
    ["https://mail.example.com", false],
    ["https://localhost.example.com", false],
  ])("warns about a link that opens nowhere else: %s", async (origin, warns) => {
    const user = await make(() => json(201, { link: `${origin}/register#invite=xyz`, expiresAt }));
    await screen.findByLabelText(/Invite link/);
    const text = "This link opens only on the computer that runs the server. To reach it from other computers, put a proxy "
      + "with https in front of it and set public_url in its settings to that https:// address. Restart the server, "
      + "then make a new link.";
    expect(screen.queryAllByRole("alert").map((alert) => alert.textContent)).toEqual(warns ? [text] : []);
    // Nobody is told to send a link that does not open.
    expect(screen.queryAllByText(/Copy this link now/)).toHaveLength(warns ? 0 : 1);
    await user.click(screen.getByRole("button", { name: "Copy link" }));
    expect((await screen.findByText(/^Copied\./)).textContent).toBe(warns ? "Copied." : "Copied. Now send it to your colleague.");
  });

  it("shows the form only when it knows who is asking, or cannot know", async () => {
    let answer: (response: Response) => void;
    vi.stubGlobal("fetch", () => new Promise<Response>((resolve) => { answer = resolve; }));
    await open("/people");
    expect(screen.queryByLabelText("Email")).not.toBeInTheDocument();
    expect(screen.getByRole("status", { name: "Loading" })).toBeInTheDocument();
    await act(async () => answer(refusal(500, "INTERNAL", "Something went wrong on the server.")));
    expect(screen.getByLabelText("Email")).toBeInTheDocument();
  });

  it("selects the link when the clipboard refuses", async () => {
    const user = await make();
    await screen.findByLabelText(/Invite link/);
    vi.spyOn(navigator.clipboard, "writeText").mockRejectedValue(new DOMException("No.", "NotAllowedError"));
    await user.click(screen.getByRole("button", { name: "Copy link" }));
    expect(await screen.findByText("The link is selected. Copy it (Ctrl+C or Cmd+C).")).toHaveAttribute("role", "status");
  });

  it("marks an address that has an account", async () => {
    await make(() => refusal(409, "EMAIL_TAKEN", "This email address is already in use."));
    expect((await screen.findByRole("alert")).textContent).toBe("This address has an account already. The person can sign in.");
    expect(screen.getByLabelText("Email")).toHaveFocus();
  });

  it("tells a person who is no admin that this is not allowed", async () => {
    fakeServer({ "GET /auth/me": () => json(200, { ...admin, isAdmin: false }) });
    await open("/people");
    expect(await screen.findByRole("alert")).toHaveTextContent("Only an admin can invite and remove people. Ask your admin to do it.");
    expect(screen.queryByLabelText("Email")).not.toBeInTheDocument();
  });

  it("shows the refusal of the server when the right was lost meanwhile", async () => {
    await make(() => refusal(403, "FORBIDDEN", "This request is not allowed."));
    expect(await screen.findByRole("alert")).toHaveTextContent("This request is not allowed.");
  });
});

const createdAt = "2027-01-04T09:00:00Z";
const own: Person = { id: admin.id, email: admin.email, isAdmin: true, createdAt };
const bea: Person = { id: "u2", email: "bea@example.com", isAdmin: false, createdAt: "2027-01-05T09:00:00Z" };
const cem: Person = { id: "u3", email: "cem@example.com", isAdmin: true, createdAt: "2027-01-06T09:00:00Z" };
const gone = () => new Response(null, { status: 204 });

async function list(people: Person[], answers: Parameters<typeof fakeServer>[0] = {}) {
  const calls = fakeServer({ "GET /auth/me": () => json(200, admin), "GET /people": () => json(200, { people }), ...answers });
  const view = await open("/people");
  await screen.findAllByRole("listitem");
  /** What was changed. */
  const changes = () => calls.filter(([call]) => !call.startsWith("GET "));
  return { changes, calls, ...view };
}

const rows = () => screen.getAllByRole("listitem");
const row = (email: string) => rows().find((one) => within(one).queryByText(email))!;
const button = (name: string) => screen.getByRole("button", { name });
const press = (name: string) => userEvent.click(button(name));
const panel = (name: string) => screen.queryByRole("group", { name });
const frame = () => screen.getByRole("region", { name: "People" });

describe("People", () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it("shows everybody, and no buttons on the own row", async () => {
    await list([own, bea, cem]);
    expect(rows().map((one) => [...one.querySelectorAll("p, [data-slot=badge]")].map((part) => part.textContent))).toEqual([
      ["admin@example.com", "Admin", "You", "Joined 4 January 2027"],
      ["bea@example.com", "Joined 5 January 2027"],
      ["cem@example.com", "Admin", "Joined 6 January 2027"],
    ]);
    const buttons = rows().map((one) => within(one).queryAllByRole("button").map((it) => [it.textContent, it.getAttribute("aria-label")]));
    expect(buttons).toEqual([
      [],
      [["Make admin", "Make admin: bea@example.com"], ["Remove", "Remove bea@example.com"]],
      [["Remove admin right", "Remove admin right: cem@example.com"], ["Remove", "Remove cem@example.com"]],
    ]);
    expect(screen.getByText("Everyone here can see and run all migrations. Admins can also invite and remove people.")).toBeVisible();
    expect(screen.queryByText(/^Only you so far/)).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "Invite a colleague" })).toBeInTheDocument();
    // The page starts at its top and not in the form below.
    expect(screen.getByRole("heading", { level: 1, name: "People" })).toHaveFocus();
  });

  it("says so while there is nobody else", async () => {
    await list([own]);
    expect(rows()).toHaveLength(1);
    expect(screen.getByText("Only you so far. Make an invite link below.")).toBeVisible();
  });

  it("shows that it loads, and an error with a way to try again", async () => {
    let answer: (response: Response) => void = () => {};
    fakeServer({ "GET /auth/me": () => json(200, admin), "GET /people": () => new Promise((resolve) => { answer = resolve; }) });
    await open("/people");
    expect(screen.getByRole("status", { name: "Loading people" })).toBeInTheDocument();
    await act(async () => answer(refusal(500, "INTERNAL", "Something went wrong on the server.")));
    expect(screen.getByRole("alert")).toHaveTextContent("The list of people could not be loaded. Something went wrong on the server.");
    // An invite is possible all the same.
    expect(screen.getByLabelText("Email")).toBeInTheDocument();
    await press("Try again");
    expect(frame()).toHaveFocus(); // the button is gone
    await act(async () => answer(json(200, { people: [own, bea] })));
    expect(rows()).toHaveLength(2);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("asks once, then removes the person", async () => {
    const { changes } = await list([own, bea, cem], { "DELETE /people/u2": gone });
    const opener = "Remove bea@example.com";
    await press(opener);
    expect(panel(opener)).toHaveFocus();
    expect(panel(opener)).toHaveTextContent(
      "Remove bea@example.com? They are signed out now and cannot sign in again. Their migrations stay and go on.",
    );
    expect(within(row("bea@example.com")).getAllByRole("button").map((it) => it.textContent)).toEqual(["Remove", "Keep"]);
    expect(button("Remove")).toHaveAccessibleDescription(/^Remove bea@example\.com\? They are signed out/);
    await press("Keep");
    expect(panel(opener)).not.toBeInTheDocument();
    expect(button(opener)).toHaveFocus();
    await press(opener);
    await userEvent.keyboard("{Escape}");
    expect(button(opener)).toHaveFocus();
    expect(changes()).toEqual([]);

    await press(opener);
    await press("Remove");
    await waitFor(() => expect(rows()).toHaveLength(2));
    expect(changes()).toEqual([["DELETE /people/u2", undefined]]);
    expect(screen.queryByText("bea@example.com")).not.toBeInTheDocument();
    expect(frame()).toHaveFocus();
    expect(screen.getByText("bea@example.com was removed.")).toHaveAttribute("role", "status");
  });

  it("asks once, then makes an admin, and takes the right back without a question", async () => {
    const { changes } = await list([own, bea], {
      "PATCH /people/u2": () => json(200, { ...bea, isAdmin: changes().length === 1 }),
    });
    await press("Make admin: bea@example.com");
    const asks = panel("Make admin: bea@example.com");
    expect(asks).toHaveFocus();
    expect(asks).toHaveTextContent("Make bea@example.com an admin? They can then invite and remove people, also you.");
    await press("Cancel");
    expect(button("Make admin: bea@example.com")).toHaveFocus();
    await press("Make admin: bea@example.com");
    await press("Make admin");
    const take = await screen.findByRole("button", { name: "Remove admin right: bea@example.com" });
    expect(take).toHaveFocus();
    expect(within(row("bea@example.com")).getByText("Admin")).toBeInTheDocument();
    expect(screen.getByText("bea@example.com is an admin now.")).toHaveAttribute("role", "status");

    await userEvent.click(take);
    expect(await screen.findByRole("button", { name: "Make admin: bea@example.com" })).toHaveFocus();
    expect(within(row("bea@example.com")).queryByText("Admin")).not.toBeInTheDocument();
    expect(screen.getByText("bea@example.com is no longer an admin.")).toHaveAttribute("role", "status");
    expect(changes()).toEqual([["PATCH /people/u2", { isAdmin: true }], ["PATCH /people/u2", { isAdmin: false }]]);
  });

  it("does one thing for a double click, a held Enter, and a click while the server works", async () => {
    const { changes } = await list([own, bea, cem]); // the server never answers a change
    // A fast server has turned "Remove admin right" into this button before the second click.
    fireEvent.click(button("Make admin: bea@example.com"), { detail: 2 });
    expect(panel("Make admin: bea@example.com")).not.toBeInTheDocument();
    await userEvent.dblClick(button("Remove bea@example.com"));
    expect(panel("Remove bea@example.com")).toBeInTheDocument();
    fireEvent.click(button("Remove"), { detail: 2 });
    expect(changes()).toEqual([]);
    button("Keep").focus();
    await userEvent.keyboard("{Enter>8/}");
    expect(panel("Remove bea@example.com")).not.toBeInTheDocument();
    await press("Remove bea@example.com");
    await press("Remove");
    await press("Removing…");
    await press("Keep");
    await userEvent.keyboard("{Escape}");
    expect(panel("Remove bea@example.com")).toBeInTheDocument();
    expect(changes()).toHaveLength(1);

    await userEvent.dblClick(button("Remove admin right: cem@example.com"));
    await press("Remove cem@example.com");
    expect(panel("Remove cem@example.com")).not.toBeInTheDocument();
    expect(changes()).toHaveLength(2);
  });

  it.each([
    ["Remove bea@example.com", "Remove", "Keep", "DELETE /people/u2"],
    ["Make admin: bea@example.com", "Make admin", "Cancel", "PATCH /people/u2"],
  ])("shows a refusal inside the panel: %s", async (opener, yes, no, call) => {
    await list([own, bea], { [call]: () => refusal(403, "FORBIDDEN", "This request is not allowed.") });
    await press(opener);
    await press(yes);
    const alert = await screen.findByRole("alert");
    expect(panel(opener)).toContainElement(alert);
    expect(alert).toHaveTextContent("This request is not allowed.");
    expect(rows()).toHaveLength(2);
    await press(no);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(button(opener)).toHaveFocus();
  });

  it("shows a refusal on the row when there is no panel", async () => {
    await list([own, cem], { "PATCH /people/u3": () => refusal(500, "INTERNAL", "Something went wrong on the server.") });
    await press("Remove admin right: cem@example.com");
    const alert = await screen.findByRole("alert");
    expect(row("cem@example.com")).toContainElement(alert);
    expect(within(row("cem@example.com")).getByText("Admin")).toBeInTheDocument();
  });

  it.each([
    ["Remove bea@example.com", "Remove", "DELETE /people/u2"],
    ["Make admin: bea@example.com", "Make admin", "PATCH /people/u2"],
  ])("takes a person off the list whom somebody else has removed: %s", async (opener, yes, call) => {
    await list([own, bea], { [call]: () => refusal(404, "NOT_FOUND", "There is nothing at this address.") });
    await press(opener);
    await press(yes);
    await waitFor(() => expect(rows()).toHaveLength(1));
    expect(screen.getByText("bea@example.com was removed already.")).toHaveAttribute("role", "status");
    expect(frame()).toHaveFocus();
  });

  it("keeps two changes whose answers come together", async () => {
    const answers: (() => void)[] = [];
    const later = (make: () => Response) => () => new Promise<Response>((resolve) => { answers.push(() => resolve(make())); });
    await list([own, bea, cem], { "DELETE /people/u2": later(gone), "PATCH /people/u3": later(() => json(200, { ...cem, isAdmin: false })) });
    await press("Remove bea@example.com");
    await press("Remove");
    await press("Remove admin right: cem@example.com");
    await act(async () => answers.forEach((answer) => answer()));
    expect(rows()).toHaveLength(2);
    expect(button("Make admin: cem@example.com")).toBeInTheDocument();
  });

  it("has no page at the old address", async () => {
    fakeServer({ "GET /auth/me": () => json(200, admin) });
    await open("/invite");
    expect(screen.queryByLabelText("Email")).not.toBeInTheDocument();
  });
});
