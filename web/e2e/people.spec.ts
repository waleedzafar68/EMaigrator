import { expect, type Page } from "@playwright/test";
import { heading, test } from "./support";

const isTooWide = (page: Page) => page.evaluate(() => [document.documentElement, document.querySelector("main")!].some((it) => it.scrollWidth > it.clientWidth));

for (const width of [390, 1280]) {
  test(`an admin invites a person, makes them an admin and removes them, at ${width} px`, async ({ page, browser }, { repeatEachIndex }) => {
    await page.setViewportSize({ width, height: 800 });
    const email = `somebody.with.a.long.address.${width}-${repeatEachIndex}@subsidiary.example.com`;
    await page.goto("/people");
    await expect(page.getByRole("listitem").filter({ hasText: "You" })).toContainText("admin@example.com");
    await page.getByLabel("Email").fill(email);
    await page.getByRole("button", { name: "Make invite link" }).click();
    const link = await page.getByLabel(`Invite link for ${email}`).inputValue();

    const context = await browser.newContext({ storageState: { cookies: [], origins: [] } });
    const theirs = await context.newPage();
    await theirs.goto(link);
    await theirs.getByLabel("Email").fill(email);
    await theirs.getByLabel("Password", { exact: true }).fill("correct horse battery staple");
    await theirs.getByRole("button", { name: "Create account" }).click();
    await expect(heading(theirs, "Migrations")).toBeVisible();
    await expect(theirs.getByRole("link", { name: "People" })).toHaveCount(0);

    await page.reload();
    const make = page.getByRole("button", { name: `Make admin: ${email}` });
    await make.click();
    await page.getByRole("button", { name: "Make admin", exact: true }).click();
    await expect(page.getByRole("button", { name: `Remove admin right: ${email}` })).toBeFocused();
    await theirs.reload();
    await theirs.getByRole("link", { name: "People" }).click();
    await expect(theirs.getByRole("listitem").filter({ hasText: "You" })).toContainText(email);

    // Two slow clicks at one place: the question must not bring its red button under the pointer.
    const sent: string[] = [];
    page.on("request", (request) => { if (request.method() === "DELETE") sent.push(request.url()); });
    const panel = page.getByRole("group", { name: `Remove ${email}` });
    const spot = (await page.getByRole("button", { name: `Remove ${email}` }).boundingBox())!;
    const [x, y] = [spot.x + spot.width / 2, spot.y + spot.height / 2];
    await page.mouse.click(x, y);
    await expect(panel).toBeFocused();
    expect(await isTooWide(page)).toBe(false);
    await page.waitForTimeout(650); // slower than a double click
    await page.mouse.click(x, y);
    await page.waitForTimeout(300);
    expect(sent).toEqual([]);

    await panel.getByRole("button", { name: "Remove" }).click();
    await expect(page.getByRole("status").filter({ hasText: `${email} was removed.` })).toBeVisible();
    await expect(page.getByRole("region", { name: "People" })).toBeFocused();
    await expect(page.getByRole("listitem").filter({ hasText: email })).toHaveCount(0);
    expect(await isTooWide(page)).toBe(false);
    await theirs.reload();
    await expect(theirs.getByRole("button", { name: "Sign in" })).toBeVisible();
    await context.close();
  });
}
