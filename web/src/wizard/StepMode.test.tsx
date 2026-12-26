import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { json, refusal } from "../test/app";
import { aPlan, openStep, ready } from "../test/wizard";

const go = () => userEvent.click(screen.getByRole("button", { name: "Continue" }));

describe("StepMode", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("shows the saved mode, saves the chosen one and goes on", async () => {
    const page = await openStep("mode", { mode: "reconcile" }, { "PATCH /mode": (save) => save({ mode: "migrate" }) });
    expect(screen.getByRole("radio", { name: /^Check and repair/ })).toBeChecked();
    expect(screen.getByText("Copies the mail from the source to the destination. For a destination that is still empty.")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("radio", { name: /^Copy mail/ }));
    await go();
    expect(page.sent()).toEqual([["PATCH /mode", { mode: "migrate" }]]);
    await waitFor(() => expect(page.step()).toBe("from-to"));
  });

  it("can be chosen with the arrow keys", async () => {
    await openStep("mode", {});
    await userEvent.tab();
    expect(screen.getByRole("radio", { name: /^Copy mail/ })).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    expect(screen.getByRole("radio", { name: /^Check and repair/ })).toBeChecked();
  });

  it("leads on when the job was deleted in another window", async () => {
    await openStep("mode", {}, { "PATCH /mode": () => refusal(404, "NOT_FOUND", "There is nothing at this address.") });
    await go();
    expect(await screen.findByRole("link", { name: "See where this migration is now" })).toBeInTheDocument();
  });

  it("api_new_15_mode_providers_and_approve_show_the_refusal", async () => {
    const running = () => refusal(409, "INVALID_STATE", "This job is Running.");
    const steps = [
      ["mode", "PATCH /mode", "Continue"],
      ["from-to", "PATCH /endpoints", "Continue"],
      ["review", "POST /approve", "Start migration"],
    ] as const;
    for (const [step, call, button] of steps) {
      const status = step === "review" ? "AwaitingApproval" : "Draft";
      const page = await openStep(step, { ...ready, status }, { [call]: running, "GET /preflight": () => json(200, aPlan()) });
      await userEvent.click(await screen.findByRole("button", { name: button }));
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("This job is Running.");
      expect(alert).toHaveFocus();
      expect(screen.getByRole("link", { name: "See where this migration is now" })).toBeInTheDocument();
      expect(page.step()).toBe(step);
      // The button works again.
      await userEvent.click(screen.getByRole("button", { name: button }));
      expect(page.sent()).toHaveLength(2);
      page.unmount();
    }
  });
});
