import { act, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { admin, fakeServer, json, open, refusal } from "../test/app";

const link = "https://mail.example.com/register#invite=xyz";
const expiresAt = "2027-01-11T09:00:00Z";

async function make(answer = () => json(201, { link, expiresAt })) {
  // Before the page: it puts a clipboard of its own into the browser.
  const user = userEvent.setup();
  fakeServer({ "GET /auth/me": () => json(200, admin), "POST /auth/invites": answer });
  await open("/invite");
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
    await open("/invite");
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
    await open("/invite");
    expect(await screen.findByRole("alert")).toHaveTextContent("Only an admin can invite people. Ask your admin to do it.");
    expect(screen.queryByLabelText("Email")).not.toBeInTheDocument();
  });

  it("shows the refusal of the server when the right was lost meanwhile", async () => {
    await make(() => refusal(403, "FORBIDDEN", "This request is not allowed."));
    expect(await screen.findByRole("alert")).toHaveTextContent("This request is not allowed.");
  });
});
