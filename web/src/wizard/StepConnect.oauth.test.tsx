import { fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectionTestResult } from "../api/types";
import { HELP } from "../lib/help";
import { json } from "../test/app";
import { m365, openStep, workmail } from "../test/wizard";

const works: ConnectionTestResult = { ok: true, folderCount: 9, messageCount: 100, error: null };
const test = () => userEvent.click(screen.getByRole("button", { name: "Test connection" }));

describe("StepConnect (OAuth providers)", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("Microsoft 365: sends the app and the mailbox, then goes on to the scope", async () => {
    const page = await openStep("connect/to", { from: "imap", to: "graph", connections: { from: workmail, to: null } }, {
      "PUT /connection/to": (save) => save({ connections: { from: workmail, to: { ...m365, testOk: null } } }),
      "POST /connection/to/test": () => json(200, works),
    });
    expect([...page.container.querySelectorAll("main ol:not([aria-label]) li")].map((step) => step.textContent)).toEqual([
      "Register an app in the Microsoft Entra admin center.",
      "Copy its Application (client) ID and Directory (tenant) ID from the Overview page.",
      "Add the application permission Mail.ReadWrite, then grant admin consent. To limit the app to some mailboxes, do not grant it: the guide below says how.",
      "Create a client secret. Copy its Value, not its Secret ID.",
    ]);
    expect(screen.getByLabelText("Mailbox address")).toHaveAccessibleDescription("The mailbox that receives the mail, not your admin account.");
    expect(screen.getByText(/never stores/)).toHaveTextContent("The secret is deleted when the run ends, or on a later day that you choose in step 5.");
    await userEvent.type(screen.getByLabelText("Directory (tenant) ID"), "contoso");
    await userEvent.type(screen.getByLabelText("Application (client) ID"), "app-1");
    await userEvent.type(screen.getByLabelText("Mailbox address"), "alice@example.org");
    await userEvent.type(screen.getByLabelText("Client secret"), "shh");
    await test();
    expect(page.sent()[0]).toEqual(["PUT /connection/to", { auth: "GraphAppOAuth", settings: m365.settings, secret: "shh" }]);
    await screen.findByText(/^Connected\. Found 9 folders/);
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    await waitFor(() => expect(page.step()).toBe("scope"));
  });

  it("says which changes need the secret again", async () => {
    for (const [saved, label, text] of [
      [m365, "Client secret", "After a change of tenant, app or mailbox, type it again."],
      [{ ...m365, provider: "gmail", auth: "GmailServiceAccountDwd", settings: { accountEmail: "a@example.com" } }, "Service account JSON",
        "After a change of the account email, type it again."],
    ] as const) {
      const page = await openStep("connect/from", { from: saved.provider, to: "graph", connections: { from: saved, to: null } });
      expect(screen.getByLabelText(label)).toHaveAccessibleDescription(`Saved. Leave empty to keep it. ${text}`);
      if (saved === m365) {
        expect(screen.getByLabelText("Mailbox address")).toHaveAccessibleDescription("The mailbox that is copied, not your admin account.");
      }
      page.unmount();
    }
  });

  it("Google: sends the mailbox and the key file", async () => {
    const page = await openStep("connect/from", { from: "gmail", to: "graph" }, { "PUT /connection/from": (save) => save({}) });
    await userEvent.type(screen.getByLabelText("Account email"), "alice@example.com");
    // Not typed: userEvent takes { } for special keys.
    fireEvent.change(screen.getByLabelText("Service account JSON"), { target: { value: '{"type":"service_account"}' } });
    await test();
    expect(page.sent()[0]).toEqual(["PUT /connection/from", {
      auth: "GmailServiceAccountDwd", settings: { accountEmail: "alice@example.com" }, secret: '{"type":"service_account"}',
    }]);
  });

  it("g68_help_links_point_at_the_docs_site", async () => {
    expect(HELP).toEqual({
      graph: "https://emaigrator.com/docs/connectors/microsoft-365/",
      gmail: "https://emaigrator.com/docs/connectors/google-workspace/",
      imap: "https://emaigrator.com/docs/connectors/workmail-imap/",
    });
    for (const [side, from, help] of [["from", "imap", HELP.imap], ["from", "gmail", HELP.gmail], ["to", "imap", HELP.graph]] as const) {
      const page = await openStep(`connect/${side}`, { from, to: "graph" });
      const links = [...page.container.querySelectorAll("main a")].filter((a) => !a.getAttribute("href")!.startsWith("/migrations/"));
      expect(links.map((a) => a.getAttribute("href"))).toEqual([help]);
      for (const link of links) {
        expect(link).toHaveAttribute("target", "_blank");
        expect(link).toHaveAttribute("rel", "noreferrer");
      }
      page.unmount();
    }
  });
});
