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
  use: { ...devices["Desktop Chrome"], baseURL: "http://localhost:4180", actionTimeout: 15_000, trace: "retain-on-failure" },
  projects: [
    { name: "install", testMatch: "install.setup.ts" },
    { name: "chromium", dependencies: ["install"], use: { storageState: ADMIN } },
  ],
  webServer: {
    // The program too, which one test starts by itself. One set of targets, or Cargo builds the crates twice.
    command: "cargo build -q -p emaigrator --bins --example e2e_server && cargo run -q -p emaigrator --example e2e_server",
    cwd: "..",
    url: "http://127.0.0.1:4180/health",
    // The setup link of an older one was used.
    reuseExistingServer: false,
    timeout: 600_000, // when nothing is compiled yet
  },
});
