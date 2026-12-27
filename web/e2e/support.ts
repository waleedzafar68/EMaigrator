import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, type Page, test as plain } from "@playwright/test";

const inState = (name: string) => fileURLToPath(new URL(`.state/${name}`, import.meta.url));

/** The browser state of the signed-in admin. */
export const ADMIN = inState("admin.json");

/** What `e2e_server.rs` tells about itself. */
export const server = (): { setupLink: string; imapPort: number; emptyDatabaseUrls: string[] } =>
  JSON.parse(readFileSync(inState("server.json"), "utf8"));

// As in `e2e_server.rs` and `FakeGraph`.
export const ALICE = "alice@example.com";
export const BOB = "bob@example.com";
const PASSWORD = "imap-hunter2";
export const TENANT = "11111111-2222-3333-4444-555555555555";
export const CLIENT = "66666666-7777-8888-9999-000000000000";
const SECRET = "fake~client+secret&1=";

/** A browser writes one for every 4xx answer and every request that broke off. */
const HARMLESS = /^Failed to load resource: (the server responded with a status of 4|net::ERR_)/;

/** Fails when any tab of the test has an error on its console, or asks another host. */
export const test = plain.extend({
  context: async ({ context, baseURL }, provide) => {
    const wrong: string[] = [];
    context.on("console", (line) => {
      if (line.type() === "error" && !HARMLESS.test(line.text())) wrong.push(line.text());
    });
    context.on("weberror", (error) => wrong.push(String(error.error())));
    context.on("request", (request) => {
      const { protocol, origin } = new URL(request.url());
      if (protocol !== "data:" && protocol !== "blob:" && origin !== baseURL) wrong.push(`a request to ${request.url()}`);
    });
    await provide(context);
    expect(wrong).toEqual([]);
  },
});

export const heading = (page: Page, name: string) => page.getByRole("heading", { name, exact: true });

export async function register(page: Page, setupLink: string) {
  await page.goto(setupLink);
  await page.getByLabel("Email").fill("admin@example.com");
  await page.getByLabel("Password", { exact: true }).fill("correct horse battery staple");
  await page.getByRole("button", { name: "Create account" }).click();
}

export const goOn = (page: Page) => page.getByRole("button", { name: "Continue" }).click();

/** The test of a connection takes some seconds on a busy computer. */
const TESTED = { timeout: 30_000 };

export async function connectSource(page: Page, account: string) {
  await page.getByRole("radio", { name: "Other IMAP server" }).check();
  await page.getByLabel("Server", { exact: true }).fill("localhost");
  await page.getByLabel("Port").fill(String(server().imapPort));
  await page.getByLabel("Username").fill(account);
  await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
  await page.getByRole("button", { name: "Test connection" }).click();
  const found = account === ALICE ? "Found 3 folders, 17 messages." : "Found 1 folder, 60 messages.";
  await expect(page.getByText(`Connected. ${found}`)).toBeVisible(TESTED);
}

export async function connectDestination(page: Page, mailbox: string) {
  await page.getByLabel("Directory (tenant) ID").fill(TENANT);
  await page.getByLabel("Application (client) ID").fill(CLIENT);
  await page.getByLabel("Mailbox address").fill(mailbox);
  await page.getByLabel("Client secret", { exact: true }).fill(SECRET);
  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText(/^Connected\. Found/)).toBeVisible(TESTED);
}

export async function exclude(page: Page, folder: string) {
  await page.getByText("Dates, folders and log (optional)").click();
  await page.getByLabel("Exclude folders").fill(folder);
}

/** Makes a migration on the pages, up to its plan. `look`: at each step. Alice goes without her folder `Archive`. */
export async function plan(page: Page, source: string, mailbox: string, look = async () => {}) {
  await page.goto("/");
  await page.getByRole("link", { name: "New migration" }).click();
  await expect(heading(page, "What do you want to do?")).toBeVisible();
  await page.getByRole("radio", { name: "Copy mail" }).check();
  await look();
  await goOn(page);
  await expect(heading(page, "Copy mail from where to where?")).toBeVisible();
  await page.getByRole("radio", { name: "WorkMail or IMAP" }).check();
  await page.getByRole("radio", { name: "Microsoft 365" }).check();
  await look();
  await goOn(page);
  await expect(heading(page, "Connect the source: WorkMail or IMAP")).toBeVisible();
  await connectSource(page, source);
  await look();
  await goOn(page);
  await expect(heading(page, "Connect the destination: Microsoft 365")).toBeVisible();
  await connectDestination(page, mailbox);
  await look();
  await goOn(page);
  await expect(heading(page, "What do you want to copy?")).toBeVisible();
  if (source === ALICE) await exclude(page, "Archive");
  await look();
  await goOn(page);
  await expectPlan(page, source === ALICE ? ["2 folders", "12 messages"] : ["1 folder", "60 messages"]);
  await look();
}

export async function expectPlan(page: Page, numbers: string[]) {
  await expect(page.getByText("No problem found. Everything is ready to start.")).toBeVisible({ timeout: 30_000 });
  for (const text of numbers) await expect(page.getByRole("listitem").filter({ hasText: new RegExp(`^${text}$`) })).toBeVisible();
}

/** The run page says that all of it was copied, once. */
export async function expectCopied(page: Page, all: number) {
  await expect(heading(page, "Copy complete")).toBeVisible({ timeout: 60_000 });
  // A phone shows it in the table too.
  await expect(page.getByText(`${all} of ${all} messages`).filter({ visible: true }).first()).toBeVisible();
  for (const [name, value] of [["Copied", all], ["Already there", 0], ["Failed messages", 0]]) {
    await expect(page.locator(`dt:text-is("${name}") + dd`)).toHaveText(String(value));
  }
}

/** How many messages a mailbox of the fake Microsoft 365 holds: the program counts them when it tests a connection. */
export async function held(page: Page, mailbox: string): Promise<number> {
  const ask = async (method: string, path: string, data?: object) => {
    const answer = await page.request.fetch(`/api/v1/migrations${path}`, { method, data });
    expect(answer.status(), `${method} ${path}`).toBeLessThan(300);
    return answer.json();
  };
  const { id } = await ask("POST", "");
  await ask("PATCH", `/${id}/endpoints`, { from: "imap", to: "graph" });
  const settings = { tenantId: TENANT, clientId: CLIENT, accountEmail: mailbox };
  await ask("PUT", `/${id}/connection/to`, { auth: "GraphAppOAuth", settings, secret: SECRET });
  return (await ask("POST", `/${id}/connection/to/test`)).messageCount;
}
