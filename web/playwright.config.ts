import { defineConfig, devices } from "@playwright/test";
import { ADMIN } from "./e2e/support";

export default defineConfig({
  testDir: "./e2e",
  // A left-over test.only would run alone and leave the job green.
  forbidOnly: !!process.env.CI,
  // One server for all, and its setup link works once.
  workers: 1,
  timeout: 90_000,
  expect: { timeout: 10_000 },
  // No retries, so an unsteady test is seen.
  use: { ...devices["Desktop Chrome"], baseURL: "http://localhost:4180", trace: "retain-on-failure" },
  projects: [
    { name: "install", testMatch: "install.setup.ts" },
    { name: "chromium", dependencies: ["install"], use: { storageState: ADMIN } },
  ],
  webServer: {
    command: "cargo run -q -p emaigrator --example e2e_server",
    cwd: "..",
    url: "http://127.0.0.1:4180/health",
    // The setup link of an older one was used.
    reuseExistingServer: false,
    timeout: 600_000, // when nothing is compiled yet
  },
});
