import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createBrowserRouter, RouterProvider, type RouteObject } from "react-router-dom";
import { afterEach, describe, expect, it, vi } from "vitest";
import { router } from "../app/router";
import { admin, fakeServer, json, open, refusal } from "../test/app";
import { aMigration } from "../test/fixtures";

const signIn = () => userEvent.click(screen.getByRole("button", { name: "Sign in" }));

async function fill() {
  // The router has the address a moment before the page is drawn.
  await userEvent.type(await screen.findByLabelText("Email"), "admin@example.com");
  await userEvent.type(screen.getByLabelText("Password"), "wrong");
}

describe("Login", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("signs in once for a double click, and leads to the dashboard", async () => {
    let answer: (response: Response) => void;
    const fetch = vi.fn(() => new Promise<Response>((resolve) => { answer = resolve; }));
    vi.stubGlobal("fetch", fetch);
    await open("/login");
    await fill();
    const button = screen.getByRole("button", { name: "Sign in" });
    await userEvent.dblClick(button);
    expect(fetch).toHaveBeenCalledOnce();
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveFocus();
    answer!(json(200, admin));
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    expect(router.state.historyAction).toBe("REPLACE");
  });

  it("puts the focus on the heading of the page after the sign-in", async () => {
    fakeServer({ "POST /auth/login": () => json(200, admin), "GET /auth/me": () => json(200, admin) });
    await open("/login");
    await fill();
    await signIn();
    await waitFor(() => expect(screen.getByRole("heading", { level: 1, name: "Migrations" })).toHaveFocus());
  });

  it("leaves the focus alone when the page is opened by its address", async () => {
    fakeServer({ "GET /auth/me": () => json(200, admin) });
    window.history.replaceState(null, "", "/");
    const fresh = createBrowserRouter(router.routes as RouteObject[]);
    await act(async () => render(<RouterProvider router={fresh} />));
    expect(screen.getByRole("heading", { level: 1, name: "Migrations" })).not.toHaveFocus();
    fresh.dispose();
  });

  it("leads back to the page on which the session ended", async () => {
    let isOver = false;
    const job = aMigration();
    const at = `/migrations/${job.id}`;
    fakeServer({
      "GET /auth/me": () => json(200, admin), "GET /providers": () => json(200, []), [`GET ${at}`]: () => json(200, job),
      [`PATCH ${at}/mode`]: () => (isOver ? refusal(401, "UNAUTHENTICATED", "Sign in first.") : json(200, job)),
      "POST /auth/login": () => json(200, admin),
    });
    await open(`${at}/mode?a=1`);
    isOver = true;
    await userEvent.click(await screen.findByRole("button", { name: "Continue" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/login"));
    await fill();
    await signIn();
    await waitFor(() => expect(router.state.location.pathname + router.state.location.search).toBe(`${at}/mode?a=1`));
    await waitFor(() => expect(screen.getByRole("heading", { level: 2 })).toHaveFocus());
  });

  it.each(["https://evil.example/", "//evil.example/", "/\\evil.example/", "/\t/evil.example/", "/\n/evil.example/", "//", "javascript:alert(1)", "", 7])("leads only to a page of this app, not to %s", async (from) => {
    fakeServer({ "POST /auth/login": () => json(200, admin) });
    await act(() => router.navigate("/login", { state: { from } }));
    render(<RouterProvider router={router} />);
    await fill();
    await signIn();
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
  });

  it("says that a sign-in is wrong, and keeps the email", async () => {
    fakeServer({ "POST /auth/login": () => refusal(401, "INVALID_CREDENTIALS", "The email address or the password is wrong.") });
    await open("/login");
    await fill();
    await signIn();
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(
      /^Wrong email or password\. After several wrong tries the right password is refused too, for up to 15 minutes\.$/,
    );
    expect(alert).toHaveFocus();
    expect(router.state.location.pathname).toBe("/login");
    expect(screen.getByLabelText("Email")).toHaveValue("admin@example.com");
  });

  it("shows a notice until the first try, and never again", async () => {
    let answer = () => refusal(401, "INVALID_CREDENTIALS", "Wrong.");
    fakeServer({ "POST /auth/login": () => answer() });
    await act(() => router.navigate("/login", { state: { notice: "Password changed. Sign in." } }));
    render(<RouterProvider router={router} />);
    expect(screen.getByRole("status")).toBeInTheDocument();
    await fill();
    await signIn();
    await screen.findByRole("alert");
    // It would stand there only for a moment, between the answer and the next page.
    const seen: string[] = [];
    const watch = new MutationObserver(() => seen.push(document.body.textContent!));
    watch.observe(document.body, { childList: true, subtree: true });
    answer = () => json(200, admin);
    await signIn();
    await screen.findByRole("heading", { name: "Migrations" });
    watch.disconnect();
    expect(seen.filter((text) => text.includes("Password changed."))).toEqual([]);
  });

  it.each([
    ["42", "Too many tries. Wait 42 seconds, then try again."],
    ["1", "Too many tries. Wait 1 second, then try again."],
    [null, "Too many tries. Wait a moment, then try again."],
  ])("says how long to wait: Retry-After %s", async (wait, text) => {
    const headers = wait ? { "Retry-After": wait } : undefined;
    fakeServer({ "POST /auth/login": () => refusal(429, "RATE_LIMITED", "Limited.", undefined, headers) });
    await open("/login");
    await fill();
    await signIn();
    expect((await screen.findByRole("alert")).textContent).toBe(text);
  });

  it("shows the trace id of an error of the server", async () => {
    const text = "Something went wrong on the server. If it happens again, report it with the trace id under Technical details.";
    fakeServer({ "POST /auth/login": () => refusal(500, "INTERNAL", text) });
    await open("/login");
    await fill();
    await signIn();
    expect(await screen.findByRole("alert")).toHaveTextContent(text);
    await userEvent.click(screen.getByRole("button", { name: "Technical details" }));
    expect(screen.getByRole("alert")).toHaveTextContent("trace: 4f9c21a8");
  });

  it("names a field that the page does not have", async () => {
    const fields = { email: ["Not an address."], deviceName: ["Too long."] };
    fakeServer({ "POST /auth/login": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", fields) });
    await open("/login");
    await fill();
    await signIn();
    expect(await screen.findByText("device name: Too long.")).toBeInTheDocument();
    expect(screen.getAllByText(/Not an address\./)).toHaveLength(1);
    expect(screen.getByLabelText("Email")).toHaveFocus();
  });

  it("leads to the reset and to the page for a code", async () => {
    fakeServer({});
    await open("/login");
    expect(screen.getByRole("link", { name: "Forgot password?" })).toHaveAttribute("href", "/reset");
    expect(screen.getByRole("link", { name: "First time here? Enter your setup or invite code" })).toHaveAttribute("href", "/register");
  });

  it("has fields that a password manager knows, and shows the password on demand", async () => {
    fakeServer({});
    await open("/login");
    const password = screen.getByLabelText("Password");
    expect(screen.getByLabelText("Email")).toHaveAttribute("autocomplete", "username");
    expect(password).toHaveAttribute("autocomplete", "current-password");
    expect(password).toHaveAttribute("type", "password");
    await userEvent.click(screen.getByRole("button", { name: "Show password" }));
    expect(password).toHaveAttribute("type", "text");
    expect(screen.getByRole("button", { name: "Hide password" })).toBeInTheDocument();
    // A browser may send a text that it checks to a service, and now the password is a text.
    expect(password).toHaveAttribute("spellcheck", "false");
  });
});
