import { expect, type Page } from "@playwright/test";
import { BOB, EMPTY, expectCopied, heading, held, openResults, plan, test } from "./support";

/** The copy of Bob's 60 messages, which takes at least 12 s. */
async function run(page: Page, mailbox: string) {
  await plan(page, BOB, mailbox);
  await page.getByRole("button", { name: "Start migration" }).click();
  await expect(heading(page, "Copying your mail")).toBeVisible();
}

/** How many of the 60 messages the page shows as done. */
const shown = async (page: Page) => parseInt(await page.getByText(/^\d+ of 60 messages$/).filter({ visible: true }).innerText());

/** The page shows more and more messages, so it hears from the server. */
async function moves(page: Page, timeout?: number) {
  const before = await shown(page);
  await expect.poll(() => shown(page), { timeout, intervals: [100] }).toBeGreaterThan(before);
}

test("a_lost_connection_heals", async ({ page, context }, { repeatEachIndex }) => {
  await run(page, `lost-${repeatEachIndex}@new.example.com`);
  const second = await context.newPage();
  await second.goto(page.url());
  await moves(page);
  const events = "**/api/v1/events*";
  await page.route(events, (route) => route.abort());
  await page.reload();
  // Not the hidden one for screen readers.
  const notice = page.locator("p:not([role])", { hasText: "This page lost its connection to EMaigrator" });
  await expect(notice).toBeVisible();
  const before = await shown(page);
  await expect.poll(() => shown(second), { intervals: [100] }).toBeGreaterThan(before);
  // The other tab pauses, so the copy is not over when the next poll, up to 10 s later, tells this one.
  await second.getByRole("button", { name: "Pause" }).click();
  await expect(heading(page, "Copy paused")).toBeVisible({ timeout: 15_000 });
  // The poll brings the numbers too. A message that ended just after it comes with the next one.
  await expect.poll(async () => (await shown(page)) - (await shown(second)), { timeout: 15_000 }).toBe(0);
  expect(await shown(page)).toBeGreaterThan(before);
  await expect(notice).toBeVisible();

  await page.unroute(events);
  await expect(notice).toBeHidden();
  const streams: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname === "/api/v1/events") streams.push(request.url());
  });
  await page.getByRole("button", { name: "Resume" }).click();
  // The answer to Resume is here, which can bring a number of its own.
  await expect(page.getByRole("button", { name: "Pause" })).toBeVisible();
  await moves(page, 5_000); // sooner than by polling
  await expectCopied(page, 60);
  expect(streams).toEqual([]); // one stream until the end, not a new one again and again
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
  // The copy has stopped: the same number twice, 2 s apart.
  const arrived = [-1];
  const isStill = async () => {
    arrived.unshift((await held(mailbox)).Inbox);
    return arrived[0] === arrived[1];
  };
  await expect.poll(isStill, { intervals: [2_000], timeout: 10_000 }).toBe(true);
  expect(arrived[0]).toBeLessThan(60);

  await page.getByRole("button", { name: "Resume" }).click();
  await expect(heading(second, "Copying your mail")).toBeVisible();
  await expectCopied(page, 60);
  expect(await held(mailbox)).toEqual({ ...EMPTY, Inbox: 60 });
  await expectCopied(second, 60);
});

test("the_keyboard_alone_can_run_a_job", async ({ page }, { repeatEachIndex }) => {
  await plan(page, BOB, `keyboard-${repeatEachIndex}@new.example.com`);
  const reach = async (role: "button" | "link", name: string) => {
    const target = page.getByRole(role, { name, exact: true });
    await expect(target).toBeVisible();
    for (let tabs = 0; tabs < 30 && !(await target.evaluate((it) => it === document.activeElement)); tabs++) {
      await page.keyboard.press("Tab");
    }
    await expect(target).toBeFocused();
    return target;
  };
  const press = async (...what: Parameters<typeof reach>) => {
    await reach(...what);
    await page.keyboard.press("Enter");
  };
  /** Now, without a wait. */
  const hasFocus = () => page.evaluate(() => document.activeElement !== document.body);

  await press("button", "Start migration");
  // With a wait: the focus is on nothing while the wizard reads the job again.
  await expect(heading(page, "Copying your mail")).toBeFocused();
  await press("button", "Cancel");
  expect(await hasFocus()).toBe(true);
  await expect(page.getByRole("button", { name: "Go back" })).toBeVisible();
  await press("button", "Go back");
  expect(await hasFocus()).toBe(true);
  await expect(page.getByRole("button", { name: "Cancel" })).toBeFocused();
  await expect(heading(page, "Copy finished")).toBeVisible({ timeout: 60_000 });
  // The buttons went away under the focus.
  expect(await hasFocus()).toBe(true);
  const events = "**/api/v1/events*";
  await page.route(events, (route) => route.abort());
  await openResults(page, () => press("link", "See the results"));
  await expect(heading(page, "Copy complete")).toBeFocused();
  // The line is back, and the page hides its result until it has read the job.
  const again = await reach("button", "Run a second pass");
  await page.route(/\/api\/v1\/migrations\/[^/]+$/, async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 1_500));
    await route.continue();
  });
  await page.unroute(events);
  await expect(heading(page, "Copy ended")).toBeFocused();
  await expect(again).toBeHidden();
  await expect(heading(page, "Copy complete")).toBeVisible();
  await expect(again).toBeFocused();
});
