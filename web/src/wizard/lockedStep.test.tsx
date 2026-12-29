import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { fakeEventSource } from "../test/fakeEventSource";
import { m365, openStep, ready, workmail } from "../test/wizard";

describe("a step of a job that takes no change", () => {
  afterEach(() => vi.unstubAllGlobals());

  it.each(["mode", "from-to", "connect/from", "connect/to", "scope"])("%s shows its values, locked, and leads on", async (step) => {
    fakeEventSource();
    const page = await openStep(step, { ...ready, status: "Running" });
    expect(screen.getByText(/^This migration has started/).closest("p")).toHaveFocus(); // not the heading behind it
    for (const control of page.container.querySelectorAll("fieldset input, fieldset select, fieldset textarea, fieldset button")) {
      expect(control).toBeDisabled();
    }
    await userEvent.click(screen.getByRole("link", { name: "See where it is now" }));
    await waitFor(() => expect(page.step()).toBe("run"));
  });

  it.each([
    [null, "This migration was cancelled."],
    ["2027-01-04T09:10:00Z", "This migration has started, so its settings cannot be changed."],
  ])("says whether a cancelled job had started: %s", async (startedAt, text) => {
    await openStep("mode", { ...ready, status: "Cancelled", startedAt });
    expect(screen.getByText(/^This migration/)).toHaveTextContent(`${text} For other settings, make a new migration.`);
  });

  it("can be discarded only while nothing is copied, and leads back from the second step on", async () => {
    fakeEventSource();
    const discard = () => screen.queryByRole("button", { name: "Discard this migration" });
    for (const [status, isOffered] of [
      ["Draft", true], ["PreFlight", true], ["AwaitingApproval", true], ["Running", false], ["Paused", false],
      ["Completed", false], ["Partial", false], ["Failed", false], ["Cancelled", false],
    ] as const) {
      const page = await openStep("connect/to", { ...ready, status });
      expect(Boolean(discard()), status).toBe(isOffered);
      await userEvent.click(screen.getByRole("link", { name: "Back" }));
      await waitFor(() => expect(page.step()).toBe("connect/from"));
      page.unmount();
    }
    for (const [step, status] of [["mode", "Draft"], ["run", "Running"]] as const) {
      const page = await openStep(step, { ...ready, status });
      expect(screen.queryByRole("link", { name: "Back" })).not.toBeInTheDocument();
      page.unmount();
    }
    const repair = await openStep("scope", { ...ready, mode: "reconcile" });
    expect(screen.getByRole("link", { name: "Back" })).toHaveAttribute("href", expect.stringMatching(/\/connect\/to$/));
    repair.unmount();
  });

  it("does not ask for a password that nobody can type", async () => {
    await openStep("connect/from", { ...ready, status: "Completed", connections: { from: { ...workmail, hasSecret: false }, to: m365 } });
    expect(screen.getByLabelText("Password")).toBeDisabled();
    expect(screen.queryByText(/Type it again|Test the connection/)).not.toBeInTheDocument();
  });

  it("is open for a draft and for a plan that waits", async () => {
    const page = await openStep("scope", { ...ready, status: "AwaitingApproval" });
    expect(screen.queryByText(/^This migration has started/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
    page.unmount();
    await openStep("scope", { ...ready, status: "PreFlight" });
    expect(screen.getByText(/^The folders are being scanned/)).toBeInTheDocument();
    expect(screen.getByLabelText("Exclude folders")).toBeDisabled();
  });
});
