import { act, renderHook, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { router } from "../app/router";
import { useMe } from "../lib/useMe";
import { admin, fakeServer, json, open, refusal } from "../test/app";

const signOut = () => userEvent.click(screen.getByRole("button", { name: /sign out/i }));

describe("AppShell", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("asks once who is signed in, and shows the address and the page for invites", async () => {
    const calls = fakeServer({ "GET /auth/me": () => json(200, admin) });
    await open("/");
    expect(await screen.findByText("admin@example.com")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("link", { name: "Invite" }));
    expect(router.state.location.pathname).toBe("/invite");
    expect(screen.getByRole("link", { name: "Invite" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("link", { name: "Dashboard" })).not.toHaveAttribute("aria-current");
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Invite a colleague");
    expect(calls.filter(([call]) => call === "GET /auth/me")).toHaveLength(1);
  });

  it("shows no page for invites to a person who is no admin", async () => {
    fakeServer({ "GET /auth/me": () => json(200, { ...admin, isAdmin: false }) });
    await open("/");
    await screen.findByText("admin@example.com");
    expect(screen.queryByRole("link", { name: "Invite" })).not.toBeInTheDocument();
  });

  it("does not look signed out when the server cannot say who is signed in", async () => {
    fakeServer({ "GET /auth/me": () => refusal(500, "INTERNAL", "Something went wrong on the server.") });
    await open("/");
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Your account could not be loaded. Something went wrong on the server. Reload this page to try again.",
    );
    expect(router.state.location.pathname).toBe("/");
    expect(screen.getByRole("button", { name: /sign out/i })).toBeInTheDocument();
  });

  it("shows no error to a person who is signed out, on the way to sign-in", async () => {
    fakeServer({ "GET /auth/me": () => refusal(401, "UNAUTHENTICATED", "Sign in first.") });
    const { result } = renderHook(() => useMe());
    await act(async () => {});
    expect(router.state.location.pathname).toBe("/login");
    expect(result.current).toEqual({ me: null, error: null });
  });

  it("keeps the focus on the button while the sign-out is under way", async () => {
    fakeServer({});
    await open("/");
    await signOut();
    const button = screen.getByRole("button", { name: /sign out/i });
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toBeEnabled();
  });

  it("signs out and leads to sign-in", async () => {
    const calls = fakeServer({ "POST /auth/logout": () => new Response(null, { status: 204 }) });
    await open("/");
    await signOut();
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    expect(calls.map(([call]) => call)).toContain("POST /auth/logout");
  });

  it("stays when the sign-out fails, because the session is still good", async () => {
    fakeServer({ "POST /auth/logout": () => refusal(500, "INTERNAL", "Something went wrong on the server.") });
    await open("/");
    await signOut();
    expect(await screen.findByRole("alert")).toHaveTextContent("You are still signed in");
    expect(router.state.location.pathname).toBe("/");
    expect(screen.getByRole("button", { name: /sign out/i })).toHaveFocus();
  });
});
