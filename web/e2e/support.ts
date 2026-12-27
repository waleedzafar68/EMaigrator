import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, type Page, test as plain } from "@playwright/test";

const inState = (name: string) => fileURLToPath(new URL(`.state/${name}`, import.meta.url));

/** The browser state of the signed-in admin. */
export const ADMIN = inState("admin.json");

/** What `e2e_server.rs` tells about itself. */
export const server = (): { setupLink: string; imapPort: number; graphUrl: string; emptyDatabaseUrls: string[] } =>
  JSON.parse(readFileSync(inState("server.json"), "utf8"));

// As in `e2e_server.rs` and `FakeGraph`.
export const ALICE = "alice@example.com";
export const BOB = "bob@example.com";
const PASSWORD = "imap-hunter2";
/** Two mailboxes with a password each. */
export const BATCH = { "batch-a@example.com": "first, of a", "batch-b@example.com": "second of b " };
export const TENANT = "11111111-2222-3333-4444-555555555555";
export const CLIENT = "66666666-7777-8888-9999-000000000000";
const SECRET = "fake~client+secret&1=";

/** Fails when any tab of the test has an error on its console, or asks another host. */
export const test = plain.extend<{ refusals: string[] }>({
  /** The 4xx answers that belong to the test, such as "403 /api/v1/auth/register". */
  refusals: [[], { option: true }],
  context: async ({ context, baseURL, refusals }, provide) => {
    const wrong: string[] = [];
    context.on("console", (line) => {
      const text = line.text();
      // A browser writes one for every request that broke off.
      if (line.type() !== "error" || text.startsWith("Failed to load resource: net::ERR_")) return;
      const status = /^Failed to load resource: the server responded with a status of (4\d\d)/.exec(text)?.[1];
      const { url } = line.location();
      if (!status || !refusals.includes(`${status} ${new URL(url).pathname}`)) wrong.push(`${text} ${url}`);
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

export async function connectSource(page: Page, account: string, password = PASSWORD, found = account === ALICE ? "Found 3 folders, 17 messages." : "Found 1 folder, 60 messages.") {
  await page.getByRole("radio", { name: "Other IMAP server" }).check();
  await page.getByLabel("Server", { exact: true }).fill("localhost");
  await page.getByLabel("Port").fill(String(server().imapPort));
  await page.getByLabel("Username").fill(account);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Test connection" }).click();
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
  await expectPlan(page, source);
  await look();
}

export async function expectPlan(page: Page, source: string) {
  const numbers = source === ALICE ? ["2 folders", "12 messages"] : ["1 folder", "60 messages"];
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

/** From the run page to the results. `follow` uses the link. */
export async function openResults(page: Page, follow: () => Promise<void>) {
  const answer = page.waitForResponse(/\/api\/.*\/results$/);
  await follow();
  expect((await answer).status()).toBe(200);
  await expect(heading(page, "Messages")).toBeVisible(); // only the results have it
}

/** What `held` tells of a new mailbox. */
export const EMPTY = { Inbox: 0, "Sent Items": 0, Drafts: 0, "Deleted Items": 0, "Junk Email": 0, Outbox: 0 };

/** The folders of a mailbox at the fake Microsoft 365, each with its number of messages. */
export async function held(mailbox: string): Promise<Record<string, number>> {
  const { graphUrl } = server();
  const body = new URLSearchParams({
    grant_type: "client_credentials", scope: "https://graph.microsoft.com/.default", client_id: CLIENT, client_secret: SECRET,
  });
  const signedIn = await fetch(`${graphUrl}/${TENANT}/oauth2/v2.0/token`, { method: "POST", body });
  const headers = { Authorization: `Bearer ${(await signedIn.json()).access_token}` };
  const answer = await fetch(`${graphUrl}/v1.0/users/${mailbox}/mailFolders?$top=100`, { headers });
  expect(answer.status).toBe(200);
  const { value }: { value: { displayName: string; totalItemCount: number }[] } = await answer.json();
  return Object.fromEntries(value.map((folder) => [folder.displayName, folder.totalItemCount]));
}
