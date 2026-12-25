import { render } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { axe } from "vitest-axe";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Dashboard } from "../routes/Dashboard";
import * as api from "../api/migrations";
import { fakeEventSource } from "../test/fakeEventSource";
import { aMigration, aProgress } from "../test/fixtures";

describe("axe a11y", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });
  it("dashboard has no detectable violations", async () => {
    fakeEventSource();
    const running = aMigration({ status: "Running", from: "imap", to: "graph", mailboxCount: 218, progress: aProgress() });
    vi.spyOn(api, "listMigrations").mockResolvedValue({ items: [running], nextAfter: null });
    const { container, findByText } = render(<MemoryRouter><Dashboard /></MemoryRouter>);
    await findByText(/218 mailboxes/i);
    const results = await axe(container);
    expect(results).toHaveNoViolations();
  });
});
