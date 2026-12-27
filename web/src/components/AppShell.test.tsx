import { act, renderHook, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { router } from "../app/router";
import { useMe } from "../lib/useMe";
import { admin, fakeServer, json, open, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration } from "../test/fixtures";

const signOut = () => userEvent.click(screen.getByRole("button", { name: /sign out/i }));

describe("AppShell", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("asks once who is signed in, and shows the address and the page for invites", async () => {
    const calls = fakeServer({ "GET /auth/me": () => json(200, admin) });
    await open("/");
    expect(await screen.findByText("admin@example.com")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("link", { name: "Invite" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Invite a colleague" })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/invite");
    expect(screen.getByRole("link", { name: "Invite" })).toHaveAttribute("aria-current", "page");
    expect(screen.getByRole("link", { name: "Migrations" })).not.toHaveAttribute("aria-current");
    expect(document.title).toBe("Invite a colleague - EMaigrator");
    expect(calls.filter(([call]) => call === "GET /auth/me")).toHaveLength(1);
  });

  it("marks Migrations as current on the list and on each page of a migration", async () => {
    fakeServer({});
    for (const address of ["/", "/migrations/m1/mode", "/migrations/m1/run", "/migrations/m1/results"]) {
      const { unmount } = await open(address);
      const link = screen.getByRole("link", { name: "Migrations" });
      expect(link, address).toHaveAttribute("aria-current", "page");
      expect(link, address).toHaveClass("bg-accent-subtle");
      expect(screen.queryAllByRole("link", { current: "page" }), address).toEqual([link]);
      // The results page has a next step of its own.
      expect(screen.getByRole("link", { name: "New migration" }).classList.contains("bg-primary"), address).toBe(!address.endsWith("/results"));
      unmount();
    }
  });

  it("reads who is signed in when a hidden tab comes back, and starts anew for another person", async () => {
    let who = () => json(200, admin);
    const calls = fakeServer({ "GET /auth/me": () => who(), "GET /migrations?limit=100": () => json(200, { items: [], nextAfter: null }) });
    const lists = () => calls.filter(([call]) => call.startsWith("GET /migrations")).length;
    await open("/");
    await screen.findByText("admin@example.com");
    const comeBack = () => act(async () => document.dispatchEvent(new Event("visibilitychange")));
    who = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
    await comeBack();
    expect(screen.getByText("admin@example.com")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    const before = lists();
    who = () => json(200, { ...admin, id: "u2", tenantId: "t2", email: "second@example.org", isAdmin: false });
    await comeBack();
    expect(screen.getByText("second@example.org")).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Invite" })).not.toBeInTheDocument();
    expect(lists()).toBeGreaterThan(before); // the list of the first person is gone at once
  });

  const second = { ...admin, id: "u2", tenantId: "t2", email: "second@example.org", isAdmin: false };

  it("starts anew when the stream finds another person signed in", async () => {
    const streams = fakeEventSource();
    let isSecond = false;
    const mine = (who: string) => [aMigration({ id: `m-${who}`, from: "imap", to: "graph" })];
    fakeServer({
      "GET /auth/me": () => json(200, isSecond ? second : admin),
      "GET /migrations?limit=100": () => json(200, { items: mine(isSecond ? "second" : "first"), nextAfter: null }),
    });
    await open("/");
    await waitFor(() => expect(streams).toHaveLength(1));
    expect(document.getElementById("open-m-first")).toBeInTheDocument();
    isSecond = true;
    act(() => streams[0].sendText("session-expired", ""));
    expect(await screen.findByText("second@example.org")).toBeInTheDocument();
    expect(screen.queryByRole("link", { name: "Invite" })).not.toBeInTheDocument();
    await waitFor(() => expect(document.getElementById("open-m-second")).toBeInTheDocument());
    expect(document.getElementById("open-m-first")).not.toBeInTheDocument();
    await waitFor(() => expect(streams).toHaveLength(2));
  });

  it("drops an answer that a later one has overtaken, also one of the page before", async () => {
    const answers: ((response: Response) => void)[] = [];
    fakeServer({ "GET /auth/me": () => new Promise((resolve) => { answers.push(resolve); }) });
    const { unmount } = await open("/");
    const comeBack = () => act(async () => document.dispatchEvent(new Event("visibilitychange")));
    await comeBack();
    await act(async () => answers[1](json(200, second)));
    await act(async () => answers[0](json(200, admin)));
    expect(screen.getByText("second@example.org")).toBeInTheDocument();
    await comeBack();
    unmount();
    await open("/");
    await act(async () => answers[2](json(200, second)));
    expect(screen.queryByText("second@example.org")).not.toBeInTheDocument();
    await act(async () => answers[3](json(200, admin)));
    expect(screen.getByText("admin@example.com")).toBeInTheDocument();
  });

  it.each(["/invite/", "/Invite"])("has the heading of the page for invites at %s", async (address) => {
    fakeServer({});
    await open(address);
    expect(screen.getByRole("heading", { level: 1 })).toHaveTextContent("Invite a colleague");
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
      "Your account could not be loaded. Reload this page. If it happens again, report the trace id under Technical details.",
    );
    await userEvent.click(screen.getByRole("button", { name: "Technical details" }));
    expect(screen.getByRole("alert")).toHaveTextContent("trace: 4f9c21a8");
    expect(router.state.location.pathname).toBe("/");
    expect(screen.getByRole("button", { name: /sign out/i })).toBeInTheDocument();
  });

  it.each([
    ["no server", () => { throw new TypeError("Failed to fetch"); }, "The server cannot be reached."],
    ["a proxy", () => new Response("<h1>Bad Gateway</h1>", { status: 502 }), "The server gave an answer we cannot read (502)."],
  ])("names no trace id when there is none: %s", async (_, answer, text) => {
    fakeServer({ "GET /auth/me": answer });
    await open("/");
    expect((await screen.findByRole("alert")).textContent).toBe(
      `Your account could not be loaded. ${text} Reload this page to try again.`,
    );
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

  it("names no trace id when a sign-out fails without one", async () => {
    fakeServer({ "POST /auth/logout": () => new Response("<h1>Bad Gateway</h1>", { status: 502 }) });
    await open("/");
    await signOut();
    expect((await screen.findByRole("alert")).textContent).toBe(
      "You are still signed in. The server gave an answer we cannot read (502). Try to sign out again.",
    );
  });

  it("stays when the sign-out fails, because the session is still good", async () => {
    fakeServer({ "POST /auth/logout": () => refusal(500, "INTERNAL", "Something went wrong on the server.") });
    await open("/");
    await signOut();
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "You are still signed in. Try to sign out again. If it happens again, report the trace id under Technical details.",
    );
    expect(router.state.location.pathname).toBe("/");
    expect(screen.getByRole("button", { name: /sign out/i })).toHaveFocus();
    await userEvent.click(screen.getByRole("button", { name: "Technical details" }));
    expect(screen.getByRole("alert")).toHaveTextContent("trace: 4f9c21a8");
  });
});
