import { act, screen, waitFor } from "@testing-library/react";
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
    expect(await screen.findByRole("status")).toHaveTextContent(
      "If this address has an account, a link is on its way. No mail set up? The link is in the server log.",
    );
    expect(calls).toEqual([["POST /auth/reset-request", { email: "admin@example.com" }]]);

    answer = () => refusal(429, "RATE_LIMITED", "Limited.", undefined, { "Retry-After": "42" });
    await ask();
    expect(await screen.findByRole("alert")).toHaveTextContent("Too many tries. Wait 42 seconds.");
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });

  it("sets a new password and leads to sign-in", async () => {
    const calls = fakeServer({ "POST /auth/reset": () => new Response(null, { status: 204 }) });
    await open("/reset#code=abc");
    expect(window.location.hash).toBe("");
    const password = screen.getByLabelText("New password");
    expect(password).toHaveAttribute("autocomplete", "new-password");
    expect(password).toHaveAccessibleDescription("At least 12 characters. Longer is better. Any characters are fine.");
    await userEvent.type(password, "correct horse battery staple{Enter}");
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(screen.getByRole("status")).toHaveTextContent("Password changed. Sign in.");
    expect(calls).toEqual([["POST /auth/reset", { code: "abc", password: "correct horse battery staple" }]]);
  });

  it("says that a link is used or too old, and leads to a new one", async () => {
    fakeServer({ "POST /auth/reset": () => refusal(404, "NOT_FOUND", "There is nothing at this address.") });
    await open("/reset#code=abc");
    await userEvent.type(screen.getByLabelText("New password"), "correct horse battery staple{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent(/^This link is used or too old\.$/);
    expect(screen.getByRole("link", { name: "Ask for a new link" })).toHaveAttribute("href", "/reset");

    // A new link in the same tab starts afresh.
    act(() => { window.location.hash = "#code=new"; });
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(screen.getByLabelText("New password")).toHaveValue("");
  });
});
