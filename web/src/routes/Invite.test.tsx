import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { admin, fakeServer, json, open, refusal } from "../test/app";

const link = "http://localhost:3000/register#invite=xyz";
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
    const field = await screen.findByLabelText<HTMLInputElement>("Invite link");
    expect(field).toHaveValue(link);
    expect(field).toHaveAttribute("readonly");
    expect(field).toHaveFocus();
    const until = new Date(expiresAt).toLocaleString(undefined, { dateStyle: "long", timeStyle: "short" });
    expect(field).toHaveAccessibleDescription(expect.stringContaining(`Valid until ${until}.`));
    expect(field).toHaveAccessibleDescription(expect.stringContaining("second@example.com"));

    const copy = screen.getByRole("button", { name: "Copy link" });
    await user.click(copy);
    expect(await screen.findByRole("status")).toHaveTextContent("Copied.");
    expect(await navigator.clipboard.readText()).toBe(link);

    // A browser has none on a page without https.
    vi.spyOn(navigator, "clipboard", "get").mockReturnValue(undefined as never);
    await user.click(copy);
    expect(await screen.findByText("Press Ctrl+C or Cmd+C to copy")).toHaveAttribute("role", "status");
    expect(field).toHaveFocus();
    expect([field.selectionStart, field.selectionEnd]).toEqual([0, link.length]);
  });

  it("selects the link when the clipboard refuses", async () => {
    const user = await make();
    await screen.findByLabelText("Invite link");
    vi.spyOn(navigator.clipboard, "writeText").mockRejectedValue(new DOMException("No.", "NotAllowedError"));
    await user.click(screen.getByRole("button", { name: "Copy link" }));
    expect(await screen.findByRole("status")).toHaveTextContent("Press Ctrl+C or Cmd+C to copy");
  });

  it("marks an address that has an account", async () => {
    await make(() => refusal(409, "EMAIL_TAKEN", "This email address is already in use."));
    expect(await screen.findByRole("alert")).toHaveTextContent("This email address is already in use.");
    expect(screen.getByLabelText("Email")).toHaveFocus();
  });

  it("tells a person who is no admin that this is not allowed", async () => {
    fakeServer({ "GET /auth/me": () => json(200, { ...admin, isAdmin: false }) });
    await open("/invite");
    expect(await screen.findByRole("alert")).toHaveTextContent("This request is not allowed.");
    expect(screen.queryByLabelText("Email")).not.toBeInTheDocument();
  });

  it("shows the refusal of the server when the right was lost meanwhile", async () => {
    await make(() => refusal(403, "FORBIDDEN", "This request is not allowed."));
    expect(await screen.findByRole("alert")).toHaveTextContent("This request is not allowed.");
  });
});
