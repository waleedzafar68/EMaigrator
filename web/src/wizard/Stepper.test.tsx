import { render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { Stepper, canAdvanceTo } from "./Stepper";
import { stepsFor } from "./steps";

describe("Stepper", () => {
  it("marks the current step and disables steps past the gate", () => {
    render(<MemoryRouter><Stepper current={1} maxReached={1} migrationId="m1" /></MemoryRouter>);
    // The prepended "mode" step shifts every index by one → index 1 is now "Providers".
    expect(screen.getByText("Providers").closest("[aria-current]")).toHaveAttribute("aria-current", "step");
    const future = screen.getByText("Review").closest("a,button,div")!;
    expect(future).toHaveAttribute("aria-disabled", "true");
  });

  it("renders the reconcile mode label and the reconcile step set", () => {
    render(
      <MemoryRouter>
        <Stepper current={1} maxReached={1} migrationId="m1" steps={stepsFor("reconcile")} mode="reconcile" />
      </MemoryRouter>,
    );
    expect(screen.getByText("Check and repair")).toBeInTheDocument();
    // Reconcile omits the review step.
    expect(screen.queryByText("Review")).not.toBeInTheDocument();
  });

  it("names every step, and says in one line where a narrow page is", () => {
    const { rerender } = render(<MemoryRouter><Stepper current={2} maxReached={3} migrationId="m1" mode="migrate" /></MemoryRouter>);
    expect(screen.getAllByRole("listitem").map((step) => step.textContent!.replace(/^\d/, ""))).toEqual([
      "Task", "Providers", "Source", "Destination", "What to copy", "Review", "Run",
    ]);
    expect(screen.getByRole("link", { name: "Destination" })).toHaveAttribute("href", "/migrations/m1/connect/to");
    expect(screen.getByText("Step 3 of 7: Source")).toBeInTheDocument();
    expect(screen.getByText("Copy")).toBeInTheDocument();
    // The first step is the choice itself.
    rerender(<MemoryRouter><Stepper current={0} maxReached={0} migrationId="m1" mode="migrate" /></MemoryRouter>);
    expect(screen.queryByText("Copy")).not.toBeInTheDocument();
  });

  it("gates forward navigation", () => {
    expect(canAdvanceTo(2, 1)).toBe(true);
    expect(canAdvanceTo(3, 1)).toBe(false);
    expect(canAdvanceTo(0, 1)).toBe(true);
  });
});
