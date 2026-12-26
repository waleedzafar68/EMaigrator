import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router-dom";
import { axe } from "vitest-axe";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Dashboard } from "../routes/Dashboard";
import * as api from "../api/migrations";
import { admin, fakeServer, json, open, refusal } from "../test/app";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration, aProgress } from "../test/fixtures";

describe("axe a11y", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });
  it("dashboard has no detectable violations", async () => {
    fakeEventSource();
    const running = aMigration({ status: "Running", from: "imap", to: "graph", mailboxCount: 218, progress: aProgress() });
    vi.spyOn(api, "listMigrations").mockResolvedValue({ items: [running], nextAfter: null });
    const { container, findByText } = render(<MemoryRouter><Dashboard /></MemoryRouter>);
    await findByText(/218 mailboxes/i);
    const results = await axe(container);
    expect(results).toHaveNoViolations();
  });

  const wrong = (field: string) => () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { [field]: ["No."] });
  const broken = () => refusal(500, "INTERNAL", "Something went wrong on the server.");
  it.each([
    ["/login", "POST /auth/login", "email"],
    ["/register", "POST /auth/register", "password"],
    ["/register#invite=xyz", "POST /auth/register", "email"],
    ["/reset", "POST /auth/reset-request", "email"],
    ["/reset#code=abc", "POST /auth/reset", "password"],
    ["/invite", "POST /auth/invites", "email"],
  ])("%s has no detectable violations, with and without errors", async (address, call, field) => {
    let answer = broken;
    fakeServer({ "GET /auth/me": () => json(200, admin), [call]: () => answer() });
    const { container } = await open(address);
    expect(await axe(container)).toHaveNoViolations();
    for (const input of container.querySelectorAll("input")) await userEvent.type(input, "a@example.com");
    await userEvent.keyboard("{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent("Something went wrong on the server.");
    expect(await axe(container)).toHaveNoViolations();
    answer = wrong(field);
    await userEvent.click(container.querySelector("[type=submit]")!);
    await waitFor(() => expect(container.querySelector("[aria-invalid=true]")).toHaveFocus());
    expect(await axe(container)).toHaveNoViolations();
  });

  it("an invite link has no detectable violations", async () => {
    const made = { link: "http://localhost:3000/register#invite=xyz", expiresAt: "2027-01-11T09:00:00Z" };
    fakeServer({ "GET /auth/me": () => json(200, admin), "POST /auth/invites": () => json(201, made) });
    const { container } = await open("/invite");
    await userEvent.type(screen.getByLabelText("Email"), "second@example.com{Enter}");
    await userEvent.click(await screen.findByRole("button", { name: "Copy link" }));
    await screen.findByText(/^The link is selected\./);
    expect(await axe(container)).toHaveNoViolations();
  });
});
