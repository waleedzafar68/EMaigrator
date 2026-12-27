import { expect } from "@playwright/test";
import { ADMIN, register, server, test } from "./support";

test("the setup link makes the first admin, once", async ({ page }) => {
  const { setupLink } = server();
  await register(page, setupLink);
  await expect(page.getByRole("link", { name: "Start your first migration" })).toBeVisible();
  await page.context().storageState({ path: ADMIN });

  await register(page, setupLink);
  await expect(page.getByRole("alert")).toContainText("This setup link is no longer valid.");
});
