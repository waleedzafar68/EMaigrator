import { expect, type Page } from "@playwright/test";
import { heading, test } from "./support";

const isTooWide = (page: Page) => page.evaluate(() => [document.documentElement, document.querySelector("main")!].some((it) => it.scrollWidth > it.clientWidth));

for (const width of [390, 1280]) {
  test(`an admin invites a person, makes them an admin and removes them, at ${width} px`, async ({ page, browser }, { repeatEachIndex }) => {
    await page.setViewportSize({ width, height: 800 });
    const email = `firstname.middlename.lastname.${width}.${repeatEachIndex}@subsidiary.example.com`;
    await page.goto("/people");
    await expect(page.getByRole("listitem").filter({ hasText: "You" })).toContainText("admin@example.com");
    await page.getByLabel("Email").fill(email);
    await page.getByRole("button", { name: "Make invite link" }).click();
    const link = await page.getByLabel(`Invite link for ${email}`).inputValue();
    expect(await isTooWide(page)).toBe(false);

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
    await expect(page.getByRole("button", { name: `End admin right: ${email}` })).toBeVisible();
    await expect(page.getByRole("listitem").filter({ hasText: email })).toBeFocused();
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
    await expect(page.getByRole("status").filter({ hasText: `${email} was removed and signed out.` })).toBeVisible();
    await expect(page.getByRole("region", { name: "People" })).toBeFocused(); // no row is below
    await expect(page.getByText(email, { exact: true })).toHaveCount(0);
    expect(await isTooWide(page)).toBe(false);
    await theirs.reload();
    await expect(theirs.getByRole("button", { name: "Sign in" })).toBeVisible();
    await context.close();
  });
}

/** The own row and six others. Gives what was sent to change one of them. */
async function sixOthers(page: Page) {
  const { id } = await (await page.request.get("/api/v1/auth/me")).json() as { id: string };
  const people = [id, "a", "b", "c", "d", "e", "f"].map((it) => ({ id: it, email: `${it}@example.com`, isAdmin: it === id, createdAt: "2026-12-01T10:00:00Z" }));
  const sent: string[] = [];
  await page.route("**/api/v1/people", (route) => route.fulfill({ json: { people } }));
  await page.route("**/api/v1/people/*", (route) => {
    sent.push(`${route.request().method()} ${route.request().url().split("/").at(-1)}`);
    return route.fulfill({ status: 204 });
  });
  await page.goto("/people");
  return sent;
}

/** A question that opens does not move the page: the second click would hit its button. */
test("a slow second click on a fresh page changes nothing", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 664 });
  const sent = await sixOthers(page);
  const name = "Make admin: a@example.com";
  const spot = (await page.getByRole("button", { name }).boundingBox())!;
  const [x, y] = [spot.x + spot.width / 2, spot.y + spot.height / 2];
  await page.mouse.click(x, y);
  await expect(page.getByRole("group", { name })).toBeFocused();
  await page.waitForTimeout(650); // slower than a double click
  await page.mouse.click(x, y);
  await page.waitForTimeout(300);
  expect(sent).toEqual([]);
});

/** The text about the last change makes no room when the next question opens: a slow second click would hit its button. */
test("a slow second click after a removal changes nothing", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  const sent = await sixOthers(page);
  await page.getByRole("button", { name: "Remove a@example.com" }).click();
  await page.getByRole("button", { name: "Remove", exact: true }).click();
  await expect(page.getByRole("status").filter({ hasText: "a@example.com was removed" })).toBeVisible();
  for (const it of ["b", "c", "d", "e", "f"]) for (const name of [`Make admin: ${it}@example.com`, `Remove ${it}@example.com`]) {
    const opener = page.getByRole("button", { name });
    await opener.scrollIntoViewIfNeeded();
    const spot = (await opener.boundingBox())!;
    const [x, y] = [spot.x + spot.width / 2, spot.y + spot.height / 2];
    await page.mouse.click(x, y);
    await expect(page.getByRole("group", { name })).toBeFocused();
    await page.waitForTimeout(650); // slower than a double click
    await page.mouse.click(x, y);
    await page.waitForTimeout(300);
    expect(sent).toEqual(["DELETE a"]);
    await page.reload();
    await page.getByRole("button", { name: "Remove a@example.com" }).click();
    await page.getByRole("button", { name: "Remove", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: "a@example.com was removed" })).toBeVisible();
    sent.pop();
  }
});
