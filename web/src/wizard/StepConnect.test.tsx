import { act, cleanup, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ConnectionTestResult } from "../api/types";
import { HELP } from "../lib/help";
import { json, refusal } from "../test/app";
import { authFailed, m365, openStep, ready, workmail } from "../test/wizard";

const chosen = { from: "imap", to: "graph", wizardStep: 2 } as const;
const works: ConnectionTestResult = { ok: true, folderCount: 14, messageCount: 3201, error: null };
const untested = { ...workmail, testedAt: null, testOk: null };

const next = () => screen.getByRole("button", { name: "Continue" });
const test = () => userEvent.click(screen.getByRole("button", { name: "Test connection" }));

/** The names of the buttons that stand out. */
const filled = () => ["Test connection", "Continue"].filter((name) => screen.getByRole("button", { name }).dataset.variant === "default");

async function fill() {
  await userEvent.selectOptions(screen.getByLabelText("Region"), "eu-west-1");
  await userEvent.type(screen.getByLabelText("Username"), "alice@example.com");
  await userEvent.type(screen.getByLabelText("Password"), "pw");
}

describe("StepConnect", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("g64_the_second_side_starts_empty_and_locked", async () => {
    const page = await openStep("connect/from", chosen, {
      "PUT /connection/from": (save) => save({ connections: { from: untested, to: null } }),
      "POST /connection/from/test": () => json(200, works),
    });
    expect(next()).toBeDisabled();
    await fill();
    expect(next()).toBeDisabled();
    const status = screen.getAllByRole("status").at(-1);
    expect(filled()).toEqual(["Test connection"]);
    expect(screen.getByText("Test the connection to continue.")).toBeInTheDocument();
    await test();
    const text = await screen.findByText("Connected. Found 14 folders, 3,201 messages.");
    expect(text.closest("[role=status]")).toBe(status); // the same element, or a screen reader says nothing
    expect(filled()).toEqual(["Continue"]);
    // No longer needed on the page, and it is not shown to the next person at this screen.
    expect(screen.getByLabelText("Password")).toHaveValue("");
    await userEvent.click(next());
    await waitFor(() => expect(page.step()).toBe("connect/to"));
    for (const label of ["Directory (tenant) ID", "Application (client) ID", "Mailbox address", "Client secret"]) {
      expect(screen.getByLabelText(label)).toHaveValue("");
    }
    expect(next()).toBeDisabled();
    expect(screen.queryByText(/Connected/)).not.toBeInTheDocument();
    page.unmount();

    await openStep("connect/from", ready);
    expect(next()).toBeEnabled();
    expect(screen.getByText("Connected. The last test passed.")).toBeInTheDocument();
    await userEvent.type(screen.getByLabelText("Username"), "x");
    expect(screen.queryByText(/Connected/)).not.toBeInTheDocument();
    expect(next()).toBeDisabled();
  });

  it("api_new_16_saved_values_are_shown_and_the_password_is_kept", async () => {
    const page = await openStep("connect/from", ready, {
      "PUT /connection/from": (save) => save({}),
      "POST /connection/from/test": () => json(200, works),
    });
    expect(screen.getByLabelText("Region")).toHaveValue("eu-west-1");
    expect(screen.getByLabelText("Username")).toHaveValue("alice@example.com");
    expect(screen.getByLabelText("Password")).toHaveValue("");
    expect(screen.getByLabelText("Password")).toHaveAccessibleDescription("Saved. Leave empty to keep it. After a change of server or username, type it again.");
    expect(next()).toBeEnabled();
    await test();
    await screen.findByText(/^Connected. Found/);
    expect(page.sent()[0]).toEqual(["PUT /connection/from", { auth: "ImapBasic", settings: workmail.settings }]);
    expect(page.sent()[0][1]).not.toHaveProperty("secret");
  });

  it("shows the saved values of another IMAP server, and the port follows the encryption", async () => {
    const settings = { preset: "custom", host: "mail.example.com", port: "143", security: "starttls", accountEmail: "alice" };
    const page = await openStep("connect/from", { ...ready, connections: { from: { ...workmail, settings }, to: m365 } }, {
      "PUT /connection/from": (save) => save({}),
    });
    expect(screen.getByRole("radio", { name: "Other IMAP server" })).toBeChecked();
    expect(screen.getByLabelText("Server")).toHaveValue("mail.example.com");
    expect(screen.getByLabelText("Port")).toHaveValue("143");
    expect(screen.getByLabelText("Encryption")).toHaveValue("starttls");
    await userEvent.selectOptions(screen.getByLabelText("Encryption"), "implicit");
    expect(screen.getByLabelText("Port")).toHaveValue("993");
    await userEvent.selectOptions(screen.getByLabelText("Encryption"), "starttls");
    expect(screen.getByLabelText("Port")).toHaveValue("143");
    // A port of the person's own stays.
    await userEvent.clear(screen.getByLabelText("Port"));
    await userEvent.type(screen.getByLabelText("Port"), "1143");
    await userEvent.selectOptions(screen.getByLabelText("Encryption"), "implicit");
    await test();
    expect(page.sent()[0]).toEqual(["PUT /connection/from", { auth: "ImapBasic", settings: { ...settings, port: "1143", security: "implicit" } }]);
  });

  it("keeps the port and the encryption together after a look at the other server", async () => {
    const page = await openStep("connect/from", ready, { "PUT /connection/from": (save) => save({}) });
    await userEvent.click(screen.getByRole("radio", { name: "Other IMAP server" }));
    await userEvent.selectOptions(screen.getByLabelText("Encryption"), "starttls");
    await userEvent.click(screen.getByRole("radio", { name: "Amazon WorkMail" }));
    await userEvent.click(screen.getByRole("radio", { name: "Other IMAP server" }));
    expect(screen.getByLabelText("Encryption")).toHaveValue("starttls");
    expect(screen.getByLabelText("Port")).toHaveValue("143");
    await userEvent.type(screen.getByLabelText("Server"), "mail.example.com");
    await test();
    expect(page.sent()[0][1]).toMatchObject({ settings: { port: "143", security: "starttls" } });
  });

  it("says when the password is deleted, and nothing about it when it is kept", async () => {
    const page = await openStep("connect/from", ready);
    expect(screen.getByText(/never stores/)).toHaveTextContent(
      "This tool copies your mail and never stores its contents. The password is deleted when the run ends, or on a later day that you choose in step 5.",
    );
    page.unmount();
    await openStep("connect/from", { ...ready, keepSecretsUntil: "2027-02-01T00:00:00Z" });
    expect(screen.getByText(/never stores/).textContent!.trim()).toBe("This tool copies your mail and never stores its contents.");
    cleanup();
    // A day that has passed keeps nothing.
    await openStep("connect/from", { ...ready, keepSecretsUntil: "2020-01-01T00:00:00Z" });
    expect(screen.getByText(/never stores/)).toHaveTextContent(/The password is deleted when the run ends/);
  });

  it("says before the list of mailboxes that one is enough for now, only at the old mailbox", async () => {
    const more = "More than one mailbox? Enter one of them here. In step 5 you list all of them, this one too, by hand or as a CSV file.";
    for (const [step, job, isThere] of [["connect/from", ready, true], ["connect/to", ready, false], ["connect/from", { ...ready, status: "Partial" as const }, false]] as const) {
      await openStep(step, job);
      expect(screen.queryAllByText(more), step).toHaveLength(isThere ? 1 : 0);
      cleanup();
    }
  });

  it("asks again for a password that the server has deleted or cannot open", async () => {
    await openStep("connect/from", { ...ready, connections: { from: { ...workmail, hasSecret: false }, to: m365 } });
    expect(screen.getByLabelText("Password")).toHaveAccessibleDescription("Type it again: the stored one is gone or cannot be used.");
    expect(screen.getByLabelText("Password")).toBeRequired();
    expect(screen.queryByText(/Connected/)).not.toBeInTheDocument();
    expect(next()).toBeDisabled();
  });

  it("mail_new_5_workmail_is_sent_as_a_preset", async () => {
    const page = await openStep("connect/from", chosen, {
      "PUT /connection/from": (save) => save({ connections: { from: untested, to: null } }),
      "POST /connection/from/test": () => json(200, works),
    });
    const region = screen.getByLabelText<HTMLSelectElement>("Region");
    expect([...region.options].map((option) => option.text)).toEqual([
      "Choose the region", "US East, N. Virginia (us-east-1)", "US West, Oregon (us-west-2)", "Europe, Ireland (eu-west-1)",
    ]);
    expect(region).toHaveValue("");
    expect(region).toBeRequired();
    expect(screen.queryByText(/awsapps/)).not.toBeInTheDocument();
    expect(screen.getByLabelText("Username")).toHaveAccessibleDescription("The full email address, for example name@company.com");
    await fill();
    expect(screen.getByText(/imap\.mail\.eu-west-1\.awsapps\.com/)).toBeInTheDocument();
    await test();
    await userEvent.click(screen.getByRole("radio", { name: "Other IMAP server" }));
    expect(next()).toBeDisabled();
    expect(screen.getByLabelText("Username")).not.toHaveAccessibleDescription();
    await userEvent.type(screen.getByLabelText("Server"), "mail.example.com");
    await test();
    await waitFor(() => expect(page.sent()).toHaveLength(4));
    expect(page.sent().filter(([call]) => call.startsWith("PUT")).map(([, body]) => body)).toEqual([
      { auth: "ImapBasic", secret: "pw", settings: { preset: "workmail", region: "eu-west-1", accountEmail: "alice@example.com" } },
      {
        auth: "ImapBasic",
        settings: { preset: "custom", host: "mail.example.com", port: "993", security: "implicit", accountEmail: "alice@example.com" },
      },
    ]);
  });

  it("f12_a_failed_test_explains_itself", async () => {
    let error = authFailed;
    const page = await openStep("connect/from", chosen, {
      "PUT /connection/from": (save) => save({ connections: { from: untested, to: null } }),
      "POST /connection/from/test": (save) => {
        save({ connections: { from: { ...untested, testOk: false, testError: error }, to: null } });
        return json(200, { ok: false, folderCount: 0, messageCount: null, error });
      },
    });
    await fill();
    await test();
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(authFailed.diagnosis);
    expect(alert).toHaveTextContent(authFailed.suggestion);
    expect(alert).not.toHaveTextContent(authFailed.detail);
    await userEvent.click(screen.getByRole("button", { name: "Technical details" }));
    expect(alert).toHaveTextContent(authFailed.detail);
    const link = () => screen.getByRole("alert").querySelector("a");
    expect(link()).toHaveAttribute("href", authFailed.helpUrl);
    expect(link()).toHaveAttribute("target", "_blank");
    expect(next()).toBeDisabled();
    expect(filled()).toEqual(["Test connection"]);
    expect(screen.getByText("The test must pass before you can continue.")).toBeInTheDocument();
    expect(screen.getByLabelText("Password")).toHaveValue("pw");

    // Also after a reload, and until something is changed.
    await page.reload();
    expect(await screen.findByRole("alert")).toHaveTextContent(authFailed.diagnosis);
    error = { ...authFailed, helpUrl: null };
    await test();
    await waitFor(() => expect(link()).toHaveAttribute("href", HELP.imap));
    error = { ...authFailed, helpUrl: HELP.graph };
    await test();
    await waitFor(() => expect(link()).toHaveAttribute("href", HELP.graph));
    await userEvent.type(screen.getByLabelText("Password"), "x");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("says \"at least\" when the server could not count all in time", async () => {
    await openStep("connect/from", ready, {
      "PUT /connection/from": (save) => save({}),
      "POST /connection/from/test": () => json(200, { ...works, folderCount: 1240, messageCount: null }),
    });
    await test();
    expect(await screen.findByText("Connected. Found at least 1,240 folders. Not everything could be counted in time."))
      .toBeInTheDocument();
  });

  it("shows a refused setting at its field, and keeps Continue locked", async () => {
    const secret = ["Type the password or secret. A saved one is used only for the same server and account."];
    const page = await openStep("connect/from", ready, {
      "PUT /connection/from": () => refusal(400, "VALIDATION_FAILED", "Check the highlighted fields.", { secret }),
    });
    await userEvent.type(screen.getByLabelText("Username"), "x");
    await test();
    expect(await screen.findByRole("alert")).toHaveTextContent(secret[0]);
    expect(screen.getByLabelText("Password")).toHaveFocus();
    expect(screen.getByLabelText("Password")).toHaveAccessibleDescription(secret[0]); // no longer "leave empty to keep it"
    expect(next()).toBeDisabled();
    expect(page.sent()).toHaveLength(1);
  });

  it("sends one test at a time, and takes no change until it has ended", async () => {
    let finish = () => {};
    const page = await openStep("connect/from", { ...ready, connections: { from: untested, to: null } }, {
      "PUT /connection/from": (save) => save({}),
      "POST /connection/from/test": () => new Promise((resolve) => { finish = () => resolve(json(200, works)); }),
    });
    await test();
    const button = await screen.findByRole("button", { name: "Testing…" });
    await userEvent.click(button);
    expect(page.sent()).toHaveLength(2);
    expect(screen.getByLabelText("Username")).toBeDisabled();
    expect(screen.getByRole("radio", { name: "Other IMAP server" })).toBeDisabled();
    await act(async () => finish());
    expect(await screen.findByText(/^Connected/)).toBeInTheDocument();
    expect(screen.getByLabelText("Username")).toBeEnabled();
    expect(screen.getByRole("button", { name: "Test connection" })).toHaveFocus();
  });

  it("asks for the providers first", async () => {
    const page = await openStep("connect/to", {});
    await waitFor(() => expect(page.step()).toBe("from-to"));
  });
});
