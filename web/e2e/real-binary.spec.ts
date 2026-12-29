import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { createServer } from "node:net";
import { fileURLToPath } from "node:url";
import { expect } from "@playwright/test";
import { register, server, test } from "./support";

const PROGRAM = fileURLToPath(new URL("../../target/debug/emaigrator", import.meta.url));

test.use({ baseURL: "http://localhost:4181", storageState: { cookies: [], origins: [] } });

/** Listens where Redis or RabbitMQ would, and counts who comes. `null`: somebody else has the port. */
async function watch(port: number) {
  let calls = 0;
  const listener = createServer((socket) => {
    calls += 1;
    socket.destroy();
  });
  try {
    await once(listener.listen(port, "127.0.0.1"), "listening");
  } catch (error) {
    if (process.env.CI || (error as NodeJS.ErrnoException).code !== "EADDRINUSE") throw error;
    return null;
  }
  return { calls: () => calls, close: () => listener.close() };
}

test("g101_only_postgresql_is_needed", async ({ page, baseURL }, testInfo) => {
  const watched = [];
  for (const port of [6379, 5672]) {
    const counter = await watch(port);
    if (counter) watched.push(counter);
    else testInfo.annotations.push({ type: "not counted", description: `port ${port} is taken` });
  }
  const program = spawn(PROGRAM, ["serve"], {
    env: {
      EMAIGRATOR_LISTEN: "127.0.0.1:4181",
      EMAIGRATOR_PUBLIC_URL: baseURL,
      EMAIGRATOR_DATABASE__URL: server().emptyDatabaseUrls[testInfo.repeatEachIndex],
      EMAIGRATOR_SECRETS__MASTER_KEY: randomBytes(32).toString("base64"),
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  try {
    let said = "";
    program.stderr.setEncoding("utf8").on("data", (text: string) => { said += text; });
    const ended = once(program, "exit");
    const line = /^Setup link: (\S+)\n/m;
    await expect.poll(() => said, { timeout: 30_000 }).toMatch(line);

    await register(page, line.exec(said)![1]);
    await expect(page.getByRole("link", { name: "Start your first migration" })).toBeVisible();
    expect((await page.request.get("/health")).status()).toBe(200);

    program.kill("SIGTERM");
    expect(await ended).toEqual([0, null]);
    expect(watched.map(({ calls }) => calls())).toEqual(watched.map(() => 0));
  } finally {
    program.kill("SIGKILL");
    for (const { close } of watched) close();
  }
});
