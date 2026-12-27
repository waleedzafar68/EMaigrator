import { expect, type Page } from "@playwright/test";
import { BOB, expectCopied, heading, held, plan, test } from "./support";

/** The copy of Bob's 60 messages, which takes at least 12 s. */
async function run(page: Page, mailbox: string) {
  await plan(page, BOB, mailbox);
  await page.getByRole("button", { name: "Start migration" }).click();
  await expect(heading(page, "Copying your mail")).toBeVisible();
}

/** The page shows more and more messages, so it hears from the server. */
async function moves(page: Page, timeout?: number) {
  const far = page.getByText(/^\d+ of 60 messages$/).filter({ visible: true });
  const done = async () => parseInt(await far.innerText());
  const before = await done();
  await expect.poll(done, { timeout }).toBeGreaterThan(before);
}

test("a_lost_connection_heals", async ({ page }, { repeatEachIndex }) => {
  await run(page, `lost-${repeatEachIndex}@new.example.com`);
  await moves(page);
  const events = "**/api/v1/events*";
  await page.route(events, (route) => route.abort());
  await page.reload();
  // Not the hidden one for screen readers.
  const notice = page.locator("p:not([role])", { hasText: "This page lost its connection to EMaigrator" });
  await expect(notice).toBeVisible();
  await moves(page, 15_000); // by polling
  await expect(notice).toBeVisible();

  await page.unroute(events);
  await expect(notice).toBeHidden();
  await expectCopied(page, 60);
});

test("pause_shows_in_a_second_tab", async ({ page, context }, { repeatEachIndex }) => {
  const mailbox = `pause-${repeatEachIndex}@new.example.com`;
  await run(page, mailbox);
  const second = await context.newPage();
  await second.goto(page.url());
  await moves(second);

  await page.getByRole("button", { name: "Pause" }).click();
  await expect(heading(second, "Copy paused")).toBeVisible({ timeout: 3_000 });
  for (const tab of [page, second]) {
    await tab.reload();
    await expect(heading(tab, "Copy paused")).toBeVisible();
  }

  await page.getByRole("button", { name: "Resume" }).click();
  await expect(heading(second, "Copying your mail")).toBeVisible();
  await expectCopied(page, 60);
  await expectCopied(second, 60);
  expect(await held(page, mailbox)).toBe(60);
});

test("the_keyboard_alone_can_run_a_job", async ({ page }, { repeatEachIndex }) => {
  await plan(page, BOB, `keyboard-${repeatEachIndex}@new.example.com`);
  const focus = page.locator(":focus");
  const press = async (role: "button" | "link", name: string) => {
    const target = page.getByRole(role, { name, exact: true });
    await expect(target).toBeVisible();
    for (let tabs = 0; tabs < 30 && !(await target.evaluate((it) => it === document.activeElement)); tabs++) {
      await page.keyboard.press("Tab");
    }
    await expect(target).toBeFocused();
    await page.keyboard.press("Enter");
  };

  await press("button", "Start migration");
  await expect(heading(page, "Copying your mail")).toBeFocused();
  await press("button", "Cancel");
  await expect(page.getByRole("button", { name: "Go back" })).toBeVisible();
  await expect(focus).toHaveCount(1);
  await press("button", "Go back");
  await expect(page.getByRole("button", { name: "Cancel" })).toBeFocused();
  await expect(heading(page, "Copy complete")).toBeVisible({ timeout: 60_000 });
  // The buttons went away under the focus.
  await expect(focus).toHaveCount(1);
  await press("link", "See the results");
  await expect(page).toHaveURL(/\/results$/);
});
