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
    expect(screen.getByRole("heading", { name: "Create the first admin" })).toBeInTheDocument();
    expect(window.location.hash).toBe("");
    expect(JSON.stringify(window.history.state)).not.toContain("abc123");
    expect(screen.queryByLabelText("Setup or invite code")).not.toBeInTheDocument();
    await fill();
    await userEvent.type(screen.getByLabelText("Organization name"), "Example");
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
    await fill();
    await send();
    expect(calls).toEqual([]);
    expect(code).toBeInvalid();
    await userEvent.type(code, " c0de ");
    await send();
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(/^This link is no longer valid\. Ask your admin for a new one\.$/);
    expect(alert).toHaveFocus();
    expect(calls[0][1]).toMatchObject({ code: "c0de" });

    await act(() => router.navigate("/login"));
    expect(screen.queryByRole("button", { name: /create/i })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Setup or invite code")).not.toBeInTheDocument();
  });

  it("g75_the_page_shows_the_rule_and_the_reason", async () => {
    const reason = "This password is on a list of common passwords.";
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
    expect(screen.queryByLabelText("Organization name")).not.toBeInTheDocument();
    await fill();
    await send();
    expect(await screen.findByRole("alert")).toHaveTextContent(taken);
    expect(screen.getByLabelText("Email")).toHaveAccessibleDescription(taken);
    expect(screen.getByLabelText("Email")).toHaveFocus();
    expect(calls[0][1]).toEqual({ code: "xyz", email: "admin@example.com", password: "correct horse battery staple" });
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
