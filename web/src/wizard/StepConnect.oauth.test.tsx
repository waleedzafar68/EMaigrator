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
    await userEvent.type(screen.getByLabelText("Tenant ID"), "contoso");
    await userEvent.type(screen.getByLabelText("Client ID"), "app-1");
    await userEvent.type(screen.getByLabelText("Account email"), "alice@example.org");
    await userEvent.type(screen.getByLabelText("Client secret"), "shh");
    await test();
    expect(page.sent()[0]).toEqual(["PUT /connection/to", { auth: "GraphAppOAuth", settings: m365.settings, secret: "shh" }]);
    await screen.findByText(/^Connected\. Found 9 folders/);
    await userEvent.click(screen.getByRole("button", { name: "Continue" }));
    await waitFor(() => expect(page.step()).toBe("scope"));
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
