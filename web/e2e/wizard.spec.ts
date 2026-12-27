import { expect, type Page } from "@playwright/test";
import {
  ALICE, BOB, CLIENT, connectDestination, connectSource, EMPTY, exclude, expectCopied, expectPlan, goOn, heading, held, openResults, plan,
  server, TENANT, test,
} from "./support";

const start = (page: Page) => page.getByRole("button", { name: "Start migration" }).click();

test("g100_the_shipped_build_scans_and_copies_in_a_browser", async ({ page }, { repeatEachIndex }) => {
  const mailbox = `wizard-${repeatEachIndex}@new.example.com`;
  await plan(page, ALICE, mailbox);
  await start(page);
  await expectCopied(page, 12);
  expect(await held(mailbox)).toEqual({ ...EMPTY, Inbox: 10, Projects: 2 });

  const [, id] = /\/migrations\/([^/]+)\/run$/.exec(page.url())!;
  const job = await page.evaluate(async (id) => (await fetch(`/api/v1/migrations/${id}`)).json(), id);
  expect(job.status).toBe("Completed");
  await openResults(page, () => page.getByRole("link", { name: "See the results" }).click());
  await expect(page).toHaveURL(`/migrations/${id}/results`);
  await expect(page.getByText("Every message that this migration covers is at the destination.", { exact: true })).toBeVisible();
  for (const [name, value] of [["Copied", "12"], ["Failed", "0"]]) await expect(page.locator(`dt:text-is("${name}") + dd`)).toHaveText(value);

  // The server names the file.
  const report = (format: string) => page.getByRole("link", { name: format });
  for (const [format, name] of [["CSV", `emaigrator-report-${id}.csv`], ["PDF", `emaigrator-report-${id}.pdf`]]) {
    const [file] = await Promise.all([page.waitForEvent("download"), report(format).click()]);
    expect([await file.failure(), file.suggestedFilename()]).toEqual([null, name]);
  }
  // A refusal leaves the page where it is. Not by the end of the session: the page reads again by itself, and a 401 leads it to the sign-in.
  // In one step, because the page can draw its links again.
  const refuse = (link: HTMLAnchorElement) => { link.href = link.href.replace("pdf", "none"); link.click(); };
  const [refused] = await Promise.all([page.waitForEvent("download"), report("PDF").evaluate(refuse)]);
  expect(await refused.failure()).not.toBeNull();
  await expect(page).toHaveURL(`/migrations/${id}/results`);
  await expect(heading(page, "Download the report")).toBeVisible();
});

test("a_reload_on_every_step_keeps_the_values", async ({ page }, { repeatEachIndex }) => {
  const mailbox = `reload-${repeatEachIndex}@new.example.com`;
  const backAndReload = async (title: string) => {
    await page.getByRole("link", { name: "Back" }).click();
    await expect(heading(page, title)).toBeVisible();
    await page.reload();
  };

  await page.goto("/migrations/new");
  // Not what the step begins with.
  await page.getByRole("radio", { name: "Check and repair" }).check();
  await goOn(page);
  await expect(heading(page, "Copy mail from where to where?")).toBeVisible();
  await backAndReload("What do you want to do?");
  await expect(page.getByRole("radio", { name: "Check and repair" })).toBeChecked();
  await page.getByRole("radio", { name: "Copy mail" }).check();
  await goOn(page);

  await goOn(page);
  await expect(heading(page, "Connect the source: WorkMail or IMAP")).toBeVisible();
  await backAndReload("Copy mail from where to where?");
  // With one source and one destination the page chooses both by itself. That they are saved shows in the headings of the next steps.
  await expect(page.getByRole("radio", { name: "WorkMail or IMAP" })).toBeChecked();
  await expect(page.getByRole("radio", { name: "Microsoft 365" })).toBeChecked();
  await goOn(page);

  await connectSource(page, BOB);
  await page.reload();
  await expect(page.getByRole("radio", { name: "Other IMAP server" })).toBeChecked();
  await expect(page.getByLabel("Server", { exact: true })).toHaveValue("localhost");
  await expect(page.getByLabel("Port")).toHaveValue(String(server().imapPort));
  await expect(page.getByLabel("Username")).toHaveValue(BOB);
  await expect(page.getByLabel("Password", { exact: true })).toHaveValue("");
  await expect(page.getByLabel("Password", { exact: true })).toHaveAccessibleDescription(/^Saved\./);
  await expect(page.getByText("Connected. The last test passed.")).toBeVisible();
  await goOn(page);

  await connectDestination(page, mailbox);
  await page.reload();
  await expect(page.getByLabel("Directory (tenant) ID")).toHaveValue(TENANT);
  await expect(page.getByLabel("Application (client) ID")).toHaveValue(CLIENT);
  await expect(page.getByLabel("Mailbox address")).toHaveValue(mailbox);
  await expect(page.getByLabel("Client secret", { exact: true })).toHaveValue("");
  await expect(page.getByLabel("Client secret", { exact: true })).toHaveAccessibleDescription(/^Saved\./);
  await goOn(page);

  await exclude(page, "Archive");
  await page.getByLabel("Only mail since").fill("2020-02-01");
  await goOn(page);
  await expect(page.getByRole("button", { name: "Start migration" })).toBeVisible({ timeout: 30_000 });
  await backAndReload("What do you want to copy?");
  await expect(page.getByLabel("Exclude folders")).toHaveValue("Archive");
  await expect(page.getByLabel("Only mail since")).toHaveValue("2020-02-01");
  // Bob has no such folder, and the plan would say so.
  await page.getByLabel("Exclude folders").fill("");
  await goOn(page);

  await expectPlan(page, BOB);
  await page.reload();
  await expectPlan(page, BOB);
  await start(page);
  await expect(heading(page, "Copying your mail")).toBeVisible();
  await page.reload();
  await expectCopied(page, 60);
});

test("no_page_scrolls_sideways_on_a_phone", async ({ page }, { repeatEachIndex }) => {
  await page.setViewportSize({ width: 320, height: 640 });
  const fits = async () => {
    expect(await page.evaluate(() => document.documentElement.scrollWidth), page.url()).toBeLessThanOrEqual(320);
    // It scrolls by itself, so the page around it would not tell.
    expect(await page.locator("main").evaluate((main) => main.scrollWidth - main.clientWidth), page.url()).toBeLessThanOrEqual(0);
  };
  await plan(page, BOB, `phone-${repeatEachIndex}@new.example.com`, fits);
  await start(page);
  await expect(heading(page, "Copying your mail")).toBeVisible();
  await fits();
  await expect(page.locator("figure svg").first()).toBeVisible(); // the chart comes with the second number
  await fits();
  await expectCopied(page, 60);
  await fits();
  await openResults(page, () => page.getByRole("link", { name: "See the results" }).click());
  await fits();
  await page.goto("/");
  await expect(page.getByRole("list").getByText(BOB).first()).toBeVisible();
  await fits();
});
