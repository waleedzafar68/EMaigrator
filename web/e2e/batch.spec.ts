import { expect } from "@playwright/test";
import { BATCH, connectDestination, connectSource, EMPTY, goOn, heading, held, test } from "./support";

test("f1_batch_from_a_csv_file_in_the_browser", async ({ page }, { repeatEachIndex }) => {
  const [[first, firstPassword], [second, secondPassword]] = Object.entries(BATCH);
  const boxes = [`batch-a-${repeatEachIndex}@new.example.com`, `batch-b-${repeatEachIndex}@new.example.com`];
  const answers: Promise<string>[] = [];
  page.on("response", (answer) => {
    // The events of the run never end. Its other answers do.
    if (!answer.headers()["content-type"]?.includes("event-stream")) answers.push(answer.text().catch(() => ""));
  });

  await page.goto("/migrations/new");
  await page.getByRole("radio", { name: "Copy mail" }).check();
  await goOn(page);
  await expect(heading(page, "Copy mail from where to where?")).toBeVisible();
  await goOn(page);
  await expect(heading(page, "Connect the source: WorkMail or IMAP")).toBeVisible();
  await connectSource(page, first, firstPassword, "Found 1 folder, 2 messages.");
  await goOn(page);
  await connectDestination(page, boxes[0]);
  await goOn(page);

  await expect(heading(page, "What do you want to copy?")).toBeVisible();
  await page.getByRole("radio", { name: /^Many mailboxes/ }).check();
  const quoted = (text: string) => `"${text}"`;
  const rows = ["source_mailbox,destination_mailbox,source_password", [first, boxes[0], quoted(firstPassword)].join(), [second, boxes[1], quoted(secondPassword)].join()];
  const file = page.getByLabel("CSV file", { exact: true });
  await file.setInputFiles({ name: "pairs.csv", mimeType: "text/csv", buffer: Buffer.from(rows.join("\r\n")) });
  await expect(file).toHaveJSProperty("validationMessage", ""); // it has been read
  await page.getByRole("button", { name: "Read the file" }).click();
  await expect(page.getByText("The file has 2 pairs. Check them below, then go on.")).toBeVisible();
  await expect(page.getByLabel(`Password for ${second}`, { exact: true })).toHaveAccessibleDescription(/^Password saved\./);
  await goOn(page);
  await page.getByRole("button", { name: "Start migration" }).click({ timeout: 30_000 });

  await expect(heading(page, "Copy finished")).toBeVisible({ timeout: 60_000 });
  const table = page.getByRole("region", { name: "Mailboxes" });
  for (const source of [first, second]) {
    const row = table.getByRole("row").filter({ hasText: source });
    await expect(row).toContainText("Finished");
    await expect(row).toContainText("2 of 2");
  }
  for (const box of boxes) expect(await held(box)).toEqual({ ...EMPTY, Inbox: 2 });
  const all = (await Promise.all(answers)).join("\n");
  expect(all).toContain(second); // the answers were read
  for (const password of [firstPassword, secondPassword]) expect(all).not.toContain(password.trim());
});
