import { expect } from "@playwright/test";
import { ALICE, EMPTY, expectCopied, heading, held, openResults, plan, test } from "./support";

test("g85_delete_my_data_on_the_results_page", async ({ page }, { repeatEachIndex }) => {
  const mailbox = `delete-${repeatEachIndex}@new.example.com`;
  await plan(page, ALICE, mailbox);
  await page.getByRole("button", { name: "Start migration" }).click();
  await expectCopied(page, 12);
  // Not before this page follows the stream: its first word makes the page read the job, so a fast click would hide a page that does not read it.
  const followed = page.waitForResponse((answer) => new URL(answer.url()).pathname === "/api/v1/events");
  await openResults(page, () => page.getByRole("link", { name: "See the results" }).click());
  await followed;
  await expect(heading(page, "Message log")).toBeVisible();

  await page.getByRole("button", { name: "Delete the stored records…" }).click();
  const panel = page.getByRole("group", { name: "Delete the stored records" });
  await expect(panel).toBeFocused();
  await expect(panel).toContainText("the folder names and the folder numbers");
  const final = "This cannot be undone. This migration cannot run again afterwards.";
  await expect(panel.getByRole("button", { name: "Delete for good" })).toHaveAccessibleDescription(final);
  const [file] = await Promise.all([page.waitForEvent("download"), panel.getByRole("link", { name: "Report as a table (CSV)" }).click()]);
  expect(await file.failure()).toBeNull();
  await panel.getByRole("button", { name: "Delete for good" }).click();

  const gone = /The records of this migration were deleted on /;
  await expect(page.getByRole("status").filter({ hasText: gone })).toHaveCount(1);
  await expect(heading(page, "Copy complete")).toBeFocused();
  // Also on a page that is read anew.
  for (const look of [async () => {}, () => page.reload()]) {
    await look();
    await expect(page.getByText(gone).filter({ visible: true }).first()).toBeVisible();
    for (const title of ["Message log", "Download the report", "Delete the stored records"]) await expect(heading(page, title)).toHaveCount(0);
    await expect(page.getByRole("button", { name: "Delete the stored records…" })).toHaveCount(0);
    await expect(page.locator('a[href*="/report"]')).toHaveCount(0);
  }
  expect(await held(mailbox)).toEqual({ ...EMPTY, Inbox: 10, Projects: 2 }); // no mail is touched
});
