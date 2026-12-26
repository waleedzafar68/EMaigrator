import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { openStep } from "../test/wizard";

describe("keyboard nav in the wizard", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("starts at the heading of the step, so that Tab leads to its first field", async () => {
    await openStep("from-to", {});
    expect(screen.getByRole("heading", { level: 2 })).toHaveFocus();
    await userEvent.tab();
    expect(screen.getAllByRole("radio")[0]).toHaveFocus();
  });
});
