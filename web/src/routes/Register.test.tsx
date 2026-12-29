import { act, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { router } from "../app/router";
import { admin, fakeServer, json, open, refusal } from "../test/app";

const send = () => userEvent.click(screen.getByRole("button", { name: "Create account" }));

async function fill() {
  await userEvent.type(screen.getByLabelText("Email"), "admin@example.com");
  await userEvent.type(screen.getByLabelText("Password"), "correct horse battery staple");
}

describe("Register", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("f10_a_setup_link_ends_on_the_dashboard", async () => {
    const calls = fakeServer({ "POST /auth/register": () => json(201, admin) });
    const storage = vi.spyOn(Storage.prototype, "setItem");
    await open("/register#setup=abc123");
    expect(screen.getByRole("heading", { name: "Create your admin account" })).toBeInTheDocument();
    expect(document.title).toBe("Create your admin account - EMaigrator");
    expect(window.location.hash).toBe("");
    // Else Back would show the address with its code again.
    expect(router.state.historyAction).toBe("REPLACE");
    expect(JSON.stringify(window.history.state)).not.toContain("abc123");
    expect(screen.queryByLabelText("Setup or invite code")).not.toBeInTheDocument();
    await fill();
    await userEvent.type(screen.getByLabelText("Organization name (optional)"), "Example");
    await send();
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    expect(router.state.historyAction).toBe("REPLACE");
    expect(calls[0]).toEqual(["POST /auth/register", {
      code: "abc123", email: "admin@example.com", password: "correct horse battery staple", organizationName: "Example",
    }]);
    expect(storage).not.toHaveBeenCalled();
  });

  it("g82_registration_needs_a_code", async () => {
    const closed = "Registration is closed. Ask an admin for an invite link.";
    const calls = fakeServer({ "POST /auth/register": () => refusal(403, "REGISTRATION_CLOSED", closed) });
    await open("/register");
    const code = screen.getByLabelText("Setup or invite code");
    // Never among the suggestions of the browser.
    expect(code).toHaveAttribute("autocomplete", "off");
    expect(code).toHaveAccessibleDescription(
      'Paste your whole link, or the part after the = sign. For a new installation the link is in the server output, '
      + 'after "Setup link:".',
    );
    expect(screen.getByLabelText("Organization name (optional)")).toHaveAccessibleDescription("Only for a setup code.");
    await fill();
    await send();
    expect(calls).toEqual([]);
    expect(code).toBeInvalid();
    await userEvent.type(code, " c0de ");
    await send();
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(new RegExp("^This code is not valid\\. Check that you copied all of it\\. For a new installation, use the newest setup link "
      + "in the server output\\. If you were invited, ask your admin for a new link\\.$"));
    expect(alert).toHaveFocus();
    expect(calls[0][1]).toMatchObject({ code: "c0de" });

    await act(() => router.navigate("/login"));
    expect(screen.queryByRole("button", { name: /create/i })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Setup or invite code")).not.toBeInTheDocument();
  });

  it("g75_the_page_shows_the_rule_and_the_reason", async () => {
    const reason = "This password is on a list of common passwords. Choose another one.";
    fakeServer({
      "POST /auth/register": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { password: [reason] }),
    });
    await open("/register#setup=abc123");
    const password = screen.getByLabelText("Password");
    const rule = "At least 12 characters. Longer is better. Any characters are fine.";
    expect(password).toHaveAccessibleDescription(rule);
    expect(screen.getByText(rule)).toBeVisible();
    expect(password).toHaveAttribute("autocomplete", "new-password");
    expect(screen.getByLabelText("Email")).toHaveAttribute("autocomplete", "username");
    await fill();
    await send();
    expect(await screen.findByRole("alert")).toHaveTextContent(reason);
    expect(password).toHaveAttribute("aria-invalid", "true");
    expect(password).toHaveAccessibleDescription(`${rule} ${reason}`);
    expect(password).toHaveFocus();
    expect(password).toHaveValue("correct horse battery staple");
  });

  it("asks an invited person for no organization, and marks an address that has an account", async () => {
    const taken = "This email address is already in use.";
    const calls = fakeServer({ "POST /auth/register": () => refusal(409, "EMAIL_TAKEN", taken) });
    await open("/register#invite=xyz");
    expect(screen.getByRole("heading", { name: "Create your account" })).toBeInTheDocument();
    expect(screen.getByText("You are invited to EMaigrator. It copies mailboxes from one mail provider to another.")).toBeVisible();
    expect(screen.queryByLabelText(/organization name/i)).not.toBeInTheDocument();
    const hint = "Use the address that your invite was made for.";
    expect(screen.getByLabelText("Email")).toHaveAccessibleDescription(hint);
    await fill();
    await send();
    expect(await screen.findByRole("alert")).toHaveTextContent(taken);
    expect(screen.getByLabelText("Email")).toHaveAccessibleDescription(`${hint} ${taken}`);
    expect(screen.getByLabelText("Email")).toHaveFocus();
    expect(calls[0][1]).toEqual({ code: "xyz", email: "admin@example.com", password: "correct horse battery staple" });
  });

  it.each([
    ["setup", 'This setup link is no longer valid. Use the newest one in the server output, after "Setup link:". '
      + "No link there? Restart the server. If there is an account already, sign in."],
    ["invite", "This link is no longer valid. Ask your admin for a new one."],
  ])("says what to do when a link is refused: %s", async (kind, text) => {
    fakeServer({ "POST /auth/register": () => refusal(403, "REGISTRATION_CLOSED", "Closed.") });
    await open(`/register#${kind}=abc123`);
    await fill();
    await send();
    expect((await screen.findByRole("alert")).textContent).toBe(text);
  });

  it("succeeds on a second try after a refusal", async () => {
    let answer = () => refusal(403, "REGISTRATION_CLOSED", "Closed.");
    const calls = fakeServer({ "POST /auth/register": () => answer() });
    await open("/register");
    await userEvent.type(screen.getByLabelText("Setup or invite code"), "wrong");
    await fill();
    await send();
    await screen.findByRole("alert");
    answer = () => json(201, admin);
    await userEvent.clear(screen.getByLabelText("Setup or invite code"));
    await userEvent.type(screen.getByLabelText("Setup or invite code"), "right");
    await send();
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    expect(calls.map(([, body]) => (body as { code?: string } | undefined)?.code)).toEqual(expect.arrayContaining(["wrong", "right"]));
  });

  it("takes a whole link as the code, and sends nothing without a code", async () => {
    const calls = fakeServer({ "POST /auth/register": () => refusal(403, "REGISTRATION_CLOSED", "Closed.") });
    await open("/register");
    const code = screen.getByLabelText("Setup or invite code");
    await fill();
    const empty = "There is no code in this text. Paste your whole link, or the part after the = sign.";
    for (const text of ["   ", "http://localhost:3000/register#setup= "]) {
      await userEvent.clear(code);
      await userEvent.type(code, text);
      await send();
      await waitFor(() => expect(code).toHaveAccessibleDescription(expect.stringContaining(empty)));
      expect(code).toHaveFocus();
    }
    expect(calls).toEqual([]);
    await userEvent.clear(code);
    await userEvent.type(code, " http://localhost:3000/register?from=mail#invite=a-b _c ");
    await send();
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0][1]).toMatchObject({ code: "a-b_c" });
  });

  it("takes a new link that is opened in the same tab", async () => {
    const calls = fakeServer({ "POST /auth/register": () => refusal(403, "REGISTRATION_CLOSED", "Closed.") });
    await open("/register#setup=old");
    await fill();
    await send();
    await screen.findByRole("alert");
    act(() => { window.location.hash = "#invite=new"; });
    expect(await screen.findByRole("heading", { name: "Create your account" })).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await waitFor(() => expect(window.location.hash).toBe(""));
    await fill();
    await send();
    await waitFor(() => expect(calls).toHaveLength(2));
    expect(calls[1][1]).toMatchObject({ code: "new" });
  });

  it("asks for the code when the link holds none for this page", async () => {
    fakeServer({});
    for (const hash of ["#setup=", "#code=abc", "#x"]) {
      const { unmount } = await open(`/register${hash}`);
      expect(screen.getByLabelText("Setup or invite code")).toHaveFocus();
      expect(window.location.hash).toBe("");
      unmount();
    }
  });
});
