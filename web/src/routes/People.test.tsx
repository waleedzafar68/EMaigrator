import { act, fireEvent, screen, within } from "@testing-library/react";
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
    expect(screen.getByText(
      "Make a link for one person and send it to them yourself. They choose their own password. "
      + "If you use a sign-in service in front of EMaigrator, such as Cloudflare Access, add them there first.",
    )).toBeVisible();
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
const service = "If you use a sign-in service in front of EMaigrator, such as Cloudflare Access, remove them there too.";
const comeBack = () => act(async () => { document.dispatchEvent(new Event("visibilitychange")); });

describe("People", () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it("shows everybody, and no buttons on the own row", async () => {
    await list([own, bea, cem]);
    expect(rows().map((one) => [...one.querySelectorAll("p:not([role=status]), [data-slot=badge]")].map((part) => part.textContent))).toEqual([
      ["admin@example.com", "Admin", "You", "Joined 4 January 2027", "Only another admin can remove you or end your admin right."],
      ["bea@example.com", "Joined 5 January 2027"],
      ["cem@example.com", "Admin", "Joined 6 January 2027"],
    ]);
    const buttons = rows().map((one) => within(one).queryAllByRole("button").map((it) => [it.textContent, it.getAttribute("aria-label")]));
    expect(buttons).toEqual([
      [],
      [["Make admin", "Make admin: bea@example.com"], ["Remove", "Remove bea@example.com"]],
      [["End admin right", "End admin right: cem@example.com"], ["Remove", "Remove cem@example.com"]],
    ]);
    expect(screen.getByText(
      "Everyone with an account is listed here, and can see and run all migrations. Admins can also invite and remove people. "
      + "Invite links that are not used yet are not listed.",
    )).toBeVisible();
    expect(screen.queryByText(/^Only you so far/)).not.toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "Invite a colleague" })).toBeInTheDocument();
    // The page starts at its top and not in the form below.
    expect(screen.getByRole("heading", { level: 1, name: "People" })).toHaveFocus();
  });

  it("has no buttons while nobody knows which row is the own one", async () => {
    await list([own, bea], { "GET /auth/me": () => refusal(500, "INTERNAL", "Something went wrong on the server.") });
    expect(within(frame()).queryAllByRole("button")).toEqual([]);
    expect(screen.queryByText("You")).not.toBeInTheDocument();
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
      "Remove bea@example.com? This signs them out at once. Their password, every link made for their address and every unused "
      + "invite link they made stop working. Their migrations stay and go on.",
    );
    expect(within(row("bea@example.com")).getAllByRole("button").map((it) => it.textContent)).toEqual(["Remove", "Keep"]);
    expect(button("Remove")).toHaveAccessibleDescription(/^Remove bea@example\.com\? This signs them out/);
    await press("Keep");
    expect(panel(opener)).not.toBeInTheDocument();
    expect(button(opener)).toHaveFocus();
    await press(opener);
    await userEvent.keyboard("{Escape}");
    expect(button(opener)).toHaveFocus();
    expect(changes()).toEqual([]);

    await press(opener);
    await press("Remove");
    const said = await screen.findByText(`bea@example.com was removed and signed out. ${service}`);
    expect(said).toHaveAttribute("role", "status");
    expect(changes()).toEqual([["DELETE /people/u2", undefined]]);
    expect(screen.queryByText("bea@example.com")).not.toBeInTheDocument();
    // At the place of the row, with nothing left to press.
    expect(rows()[1]).toContainElement(said);
    expect(within(rows()[1]).queryAllByRole("button")).toEqual([]);
    expect(row("cem@example.com")).toHaveFocus();
    // It does not stand beside the next question. Its place stays until then, or the buttons would move under the pointer.
    await press("End admin right: cem@example.com");
    expect(said).not.toBeVisible();
    expect(said).toBeInTheDocument();
    expect(rows()).toHaveLength(2); // and nobody hears of an empty row
    await press("Cancel");
    expect(rows()).toHaveLength(2);
  });

  it("gives the focus to the list when the last person was removed", async () => {
    await list([own, bea], { "DELETE /people/u2": gone });
    await press("Remove bea@example.com");
    await press("Remove");
    await screen.findByText(/^bea@example\.com was removed/);
    expect(frame()).toHaveFocus();
    expect(screen.getByText("Only you so far. Make an invite link below.")).toBeVisible();
  });

  it("asks once, then makes an admin, and asks once to end the right", async () => {
    const { changes } = await list([own, bea], {
      "PATCH /people/u2": () => json(200, { ...bea, isAdmin: changes().length === 1 }),
    });
    for (const [opener, yes, question, said, isAdmin] of [
      ["Make admin: bea@example.com", "Make admin", "Make bea@example.com an admin? They can then invite and remove people, including you.", "bea@example.com is an admin now.", true],
      [
        "End admin right: bea@example.com", "End admin right",
        "End the admin right of bea@example.com? They can still see and run all migrations, but can no longer invite or remove people. "
          + "Unused invite links they made keep working.",
        "bea@example.com is no longer an admin.", false,
      ],
    ] as const) {
      await press(opener);
      expect(panel(opener)).toHaveFocus();
      expect(panel(opener)).toHaveTextContent(question);
      await press("Cancel");
      expect(button(opener)).toHaveFocus();
      await press(opener);
      await press(yes);
      expect(await screen.findByText(said)).toHaveAttribute("role", "status");
      expect(within(row("bea@example.com")).queryAllByText("Admin")).toHaveLength(isAdmin ? 1 : 0);
      expect(changes().at(-1)).toEqual(["PATCH /people/u2", { isAdmin }]);
      // On nothing that the next Enter would press.
      expect(row("bea@example.com")).toHaveFocus();
    }
    expect(changes()).toHaveLength(2);
  });

  it.each([
    ["two separate presses of Enter", "{Enter}{Enter}"],
    ["a held Enter", "{Enter>8/}"],
  ])("makes one change for %s", async (_, keys) => {
    const { changes } = await list([own, bea, cem], { "PATCH /people/u2": () => json(200, { ...bea, isAdmin: true }) });
    await press("Make admin: bea@example.com");
    button("Make admin").focus();
    await userEvent.setup({ delay: 5 }).keyboard(keys);
    await screen.findByText("bea@example.com is an admin now.");
    await userEvent.keyboard("{Enter}");
    expect(changes()).toEqual([["PATCH /people/u2", { isAdmin: true }]]);
    expect(button("End admin right: bea@example.com")).toBeInTheDocument(); // and no question is open
  });

  it("leaves the focus where somebody types", async () => {
    let answer: (response: Response) => void = () => {};
    const { changes } = await list([own, bea], { "PATCH /people/u2": () => new Promise((resolve) => { answer = resolve; }) });
    await press("Make admin: bea@example.com");
    await press("Make admin");
    await userEvent.type(screen.getByLabelText("Email"), "dora@");
    await act(async () => answer(json(200, { ...bea, isAdmin: true })));
    await userEvent.keyboard("example.com{Enter}");
    expect(changes()).toEqual([["PATCH /people/u2", { isAdmin: true }], ["POST /auth/invites", { email: "dora@example.com" }]]);
  });

  it("does one thing for a double click, a held Enter, and a click while the server works", async () => {
    const { changes } = await list([own, bea, cem]); // the server never answers a change
    await userEvent.dblClick(button("Remove bea@example.com"));
    expect(panel("Remove bea@example.com")).toBeInTheDocument();
    fireEvent.click(button("Remove"), { detail: 2 });
    expect(changes()).toEqual([]);
    for (const [opener, no] of [["Remove bea@example.com", "Keep"], ["End admin right: cem@example.com", "Cancel"]]) {
      if (!panel(opener)) await press(opener);
      button(no).focus();
      await userEvent.keyboard("{Enter>8/}");
      expect(panel(opener)).not.toBeInTheDocument();
    }
    await press("Remove bea@example.com");
    await press("Remove");
    expect(button("Removing…")).toHaveAttribute("aria-disabled", "true");
    expect(button("Keep")).toHaveAttribute("aria-disabled", "true");
    await press("Removing…");
    await press("Keep");
    await userEvent.keyboard("{Escape}");
    expect(panel("Remove bea@example.com")).toBeInTheDocument();
    expect(changes()).toHaveLength(1);
  });

  it.each([
    ["Remove bea@example.com", "Remove", "Keep", "DELETE /people/u2"],
    ["Make admin: bea@example.com", "Make admin", "Cancel", "PATCH /people/u2"],
  ])("shows a refusal inside the panel: %s", async (opener, yes, no, call) => {
    const { changes } = await list([own, bea], { [call]: () => refusal(500, "INTERNAL", "Something went wrong on the server.") });
    await press(opener);
    button(yes).focus();
    await userEvent.setup({ delay: 5 }).keyboard("{Enter>8/}");
    const alert = await screen.findByRole("alert");
    expect(changes()).toHaveLength(1); // a held Enter does not try again
    expect(panel(opener)).toContainElement(alert);
    expect(alert).toHaveTextContent("Something went wrong on the server.");
    expect(alert).not.toHaveTextContent("It is not known");
    expect(rows()).toHaveLength(2);
    await press(no);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(button(opener)).toHaveFocus();
  });

  it("says what a lost right means, and asks who the person is now", async () => {
    let isAdmin = true;
    const forbidden = () => refusal(403, "FORBIDDEN", "This request is not allowed.");
    await list([own, bea], {
      "GET /auth/me": () => json(200, { ...admin, isAdmin }), "DELETE /people/u2": forbidden, "POST /auth/invites": forbidden,
    });
    await press("Remove bea@example.com");
    await press("Remove");
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Nothing was changed. You may no longer be an admin. Reload the page, or ask another admin.");
    expect(within(alert).getByRole("button", { name: "Technical details" })).toBeInTheDocument();
    isAdmin = false;
    await userEvent.type(screen.getByLabelText("Email"), "dora@example.com{Enter}");
    expect(await screen.findByText("Only an admin can invite and remove people. Ask your admin to do it.")).toBeVisible();
    expect(screen.queryByRole("link", { name: "People" })).not.toBeInTheDocument();
  });

  it("clears an old success when the next change starts", async () => {
    await list([own, bea, cem], { "DELETE /people/u2": gone, "DELETE /people/u3": () => refusal(500, "INTERNAL", "Something went wrong on the server.") });
    await press("Remove cem@example.com"); // both questions are open
    await press("Remove bea@example.com");
    const [first, second] = screen.getAllByRole("button", { name: "Remove" });
    await userEvent.click(first);
    const said = await screen.findByText(/^bea@example\.com was removed/);
    await userEvent.click(second);
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(said).not.toBeInTheDocument();
  });

  it("reads the list again when the answer of a change was lost", async () => {
    let people = [own, bea, cem];
    const lose = (next: Person[]) => () => { people = next; return Promise.reject(new TypeError("no answer")); };
    const { changes } = await list(people, {
      "GET /people": () => json(200, { people }),
      "PATCH /people/u2": lose([own, { ...bea, isAdmin: true }, cem]),
      "DELETE /people/u3": lose([own, { ...bea, isAdmin: true }]),
    });
    await press("Make admin: bea@example.com");
    await press("Make admin");
    expect(await within(row("bea@example.com")).findByText("Admin")).toBeInTheDocument();
    // The question is still the same one, so a second try does the same.
    expect(panel("Make admin: bea@example.com")).toContainElement(screen.getByRole("alert"));
    expect(screen.getByRole("alert")).toHaveTextContent(
      'The server cannot be reached. It is not known whether the change was made. Press "Make admin" again to be sure.',
    );
    await press("Make admin");
    expect(changes()).toEqual(Array(2).fill(["PATCH /people/u2", { isAdmin: true }]));
    await screen.findByRole("alert");
    await press("Cancel");
    await press("Remove cem@example.com");
    await press("Remove");
    expect(await screen.findByText(`cem@example.com was removed already. ${service}`)).toHaveAttribute("role", "status");
    expect(screen.queryByText("cem@example.com")).not.toBeInTheDocument();
  });

  it("reads the list again when the person comes back, and never puts an older one over a change", async () => {
    let people = [own, bea];
    const waiting: (() => void)[] = [];
    let isSlow = false;
    const read = () => {
      const answer = json(200, { people });
      return isSlow ? new Promise<Response>((resolve) => { waiting.push(() => resolve(answer)); }) : answer;
    };
    await list(people, { "GET /people": read, "DELETE /people/u2": () => { people = [own, cem]; return gone(); } });
    people = [own, bea, cem];
    await comeBack();
    expect(row("cem@example.com")).toBeInTheDocument();
    isSlow = true;
    await comeBack(); // this answer still has the person
    await press("Remove bea@example.com");
    await press("Remove");
    await screen.findByText(/^bea@example\.com was removed/);
    isSlow = false;
    await act(async () => waiting.forEach((answer) => answer()));
    expect(rows()).toHaveLength(3); // the own row, the place of the person, and the last row
    expect(row("cem@example.com")).toBeInTheDocument();
  });

  it.each([
    ["Remove bea@example.com", "Remove", "DELETE /people/u2"],
    ["Make admin: bea@example.com", "Make admin", "PATCH /people/u2"],
  ])("takes a person off the list whom somebody else has removed: %s", async (opener, yes, call) => {
    await list([own, bea], { [call]: () => refusal(404, "NOT_FOUND", "There is nothing at this address.") });
    await press(opener);
    await press(yes);
    expect(await screen.findByText(`bea@example.com was removed already. ${service}`)).toHaveAttribute("role", "status");
    expect(screen.queryByText("bea@example.com")).not.toBeInTheDocument();
  });

  it("keeps a person when it was not the server that answered 404", async () => {
    await list([own, bea], { "DELETE /people/u2": () => new Response("<h1>Not found</h1>", { status: 404 }) });
    await press("Remove bea@example.com");
    await press("Remove");
    expect(panel("Remove bea@example.com")).toContainElement(await screen.findByRole("alert"));
    expect(row("bea@example.com")).toBeInTheDocument();
  });

  it("shows what came of a removal at the place of the row, also when a newer list was there first", async () => {
    const dora = { ...cem, id: "u4", email: "dora@example.com" };
    let people = [own, bea, cem, dora];
    let answer: (response: Response) => void = () => {};
    await list(people, { "GET /people": () => json(200, { people }), "DELETE /people/u2": () => new Promise((resolve) => { answer = resolve; }) });
    await press("Remove bea@example.com");
    await press("Remove");
    people = [own, cem, dora];
    await comeBack();
    expect(rows()).toHaveLength(3);
    await act(async () => answer(gone()));
    expect(rows()).toHaveLength(4);
    expect(rows()[1]).toHaveTextContent(`bea@example.com was removed and signed out. ${service}`);
  });

  it("asks for the list once more when a change fails while an older list is on its way", async () => {
    const waiting: (() => void)[] = [];
    let isSlow = false;
    const { calls } = await list([own, bea], {
      "GET /people": () => {
        const answer = json(200, { people: [own, bea] });
        return isSlow ? new Promise<Response>((resolve) => { waiting.push(() => resolve(answer)); }) : answer;
      },
      "DELETE /people/u2": () => refusal(500, "INTERNAL", "Something went wrong on the server."),
    });
    const reads = () => calls.filter(([call]) => call === "GET /people").length;
    isSlow = true;
    await comeBack();
    const before = reads();
    await press("Remove bea@example.com");
    await press("Remove");
    await screen.findByRole("alert");
    expect(reads()).toBe(before);
    await act(async () => waiting.forEach((answer) => answer()));
    expect(reads()).toBe(before + 1);
  });

  it("keeps two changes whose answers come together", async () => {
    const answers: (() => void)[] = [];
    const later = (make: () => Response) => () => new Promise<Response>((resolve) => { answers.push(() => resolve(make())); });
    await list([own, bea, cem], { "DELETE /people/u2": later(gone), "PATCH /people/u3": later(() => json(200, { ...cem, isAdmin: false })) });
    await press("Remove bea@example.com");
    await press("Remove");
    await press("End admin right: cem@example.com");
    await press("End admin right");
    await act(async () => answers.forEach((answer) => answer()));
    expect(screen.queryByText("bea@example.com")).not.toBeInTheDocument();
    expect(button("Make admin: cem@example.com")).toBeInTheDocument();
  });

  it("has no page at the old address", async () => {
    fakeServer({ "GET /auth/me": () => json(200, admin) });
    await open("/invite");
    expect(screen.queryByLabelText("Email")).not.toBeInTheDocument();
  });
});
