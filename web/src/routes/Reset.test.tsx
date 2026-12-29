import { act, fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { router } from "../app/router";
import { fakeServer, open, refusal } from "../test/app";

describe("Reset", () => {
  afterEach(() => vi.unstubAllGlobals());

  async function ask() {
    const email = screen.getByLabelText("Email");
    await userEvent.clear(email);
    await userEvent.type(email, "admin@example.com{Enter}");
  }

  it("says the same after every request for a link", async () => {
    let answer = () => new Response(null, { status: 202 });
    const calls = fakeServer({ "POST /auth/reset-request": () => answer() });
    await open("/reset");
    await ask();
    const notice = await screen.findByRole("status");
    expect(notice).toHaveTextContent(
      "If this address has an account, there is a reset link for it. It works for 1 hour. "
      + 'No mail? Ask the person who runs the server. Without a mail server the link is in the server output, after "Reset link:".',
    );
    // So a person hears it, and an Enter that is still held down sends no second request.
    expect(notice).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    expect(calls).toEqual([["POST /auth/reset-request", { email: "admin@example.com" }]]);

    answer = () => refusal(429, "RATE_LIMITED", "Limited.", undefined, { "Retry-After": "42" });
    await ask();
    expect(await screen.findByRole("alert")).toHaveTextContent("Too many tries. Wait 42 seconds, then try again.");
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });

  it("sets a new password and leads to sign-in", async () => {
    const calls = fakeServer({ "POST /auth/reset": () => new Response(null, { status: 204 }) });
    await open("/reset#code=abc");
    expect(window.location.hash).toBe("");
    expect(router.state.historyAction).toBe("REPLACE");
    expect(document.title).toBe("Set a new password - EMaigrator");
    const password = screen.getByLabelText("New password");
    expect(password).toHaveAttribute("autocomplete", "new-password");
    expect(password).toHaveAccessibleDescription("At least 12 characters. Longer is better. Any characters are fine.");
    await userEvent.type(password, "correct horse battery staple{Enter}");
    // Not by the address: that changes before the page is drawn.
    const notice = await screen.findByRole("status");
    expect(notice).toHaveTextContent("Password changed. Sign in.");
    expect(notice).toHaveFocus();
    expect(router.state.location.pathname).toBe("/login");
    expect(calls).toEqual([["POST /auth/reset", { code: "abc", password: "correct horse battery staple" }]]);
  });

  it("shows its notice again after a refusal and a success", async () => {
    let answer = () => new Response(null, { status: 202 });
    fakeServer({ "POST /auth/reset-request": () => answer() });
    await open("/reset");
    await ask();
    await screen.findByRole("status");
    answer = () => refusal(429, "RATE_LIMITED", "Limited.");
    await ask();
    await screen.findByRole("alert");
    answer = () => new Response(null, { status: 202 });
    await ask();
    expect(await screen.findByRole("status")).toHaveFocus();
  });

  it("says that a link is used or too old, and leads to a new one", async () => {
    const old = "This link was used already, or it is too old. Ask for a new one.";
    fakeServer({ "POST /auth/reset": () => refusal(404, "NOT_FOUND", old) });
    await open("/reset#code=abc");
    await userEvent.type(screen.getByLabelText("New password"), "correct horse battery staple{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent(new RegExp(`^${old}$`));
    const again = screen.getByRole("link", { name: "Ask for a new link" });
    expect(again).toHaveAttribute("href", "/reset");
    // The browser itself must open it, because only a new page forgets the code.
    let isLeftToTheBrowser = false;
    window.addEventListener("click", (event) => { isLeftToTheBrowser = !event.defaultPrevented; event.preventDefault(); }, { once: true });
    fireEvent.click(again);
    expect(isLeftToTheBrowser).toBe(true);

    // A new link in the same tab starts afresh.
    act(() => { window.location.hash = "#code=new"; });
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(screen.getByLabelText("New password")).toHaveValue("");
  });
});
