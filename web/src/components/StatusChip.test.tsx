import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { JobStatus, MailboxStatus } from "../api/types";
import { statusBar, StatusChip } from "./StatusChip";

const WORDS: Record<JobStatus | MailboxStatus, string> = {
  Draft: "Draft", PreFlight: "Scanning", AwaitingApproval: "Needs your approval", Running: "Copying", Paused: "Paused",
  Completed: "Finished", Partial: "Needs your attention", Failed: "Failed", Cancelled: "Cancelled", Pending: "Not started",
};

describe("StatusChip", () => {
  it.each(Object.entries(WORDS) as [JobStatus, string][])("%s is a text with an icon, and no live region", (status, text) => {
    const { container } = render(<StatusChip status={status} />);
    expect(container).toHaveTextContent(new RegExp(`^${text}$`));
    expect(container.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
    expect(container.querySelector("[role], [aria-live]")).toBeNull();
  });

  it("shows a status that this page does not know as it is", () => {
    const { container } = render(<StatusChip status={"Archived" as JobStatus} />);
    expect(container).toHaveTextContent(/^Archived$/);
  });

  it("names a check and repair, and a cancel that is under way", () => {
    const { container, rerender } = render(<StatusChip status="Running" mode="reconcile" />);
    expect(container).toHaveTextContent(/^Checking$/);
    for (const status of ["Running", "Paused"] as const) {
      rerender(<StatusChip status={status} mode="reconcile" cancelling />);
      expect(container).toHaveTextContent(/^Cancelling$/);
      // Like "Cancelled", not like the work that it ends.
      expect(container.querySelector(".lucide-ban")).toBeInTheDocument();
      expect(container.firstElementChild).toHaveClass("text-idle");
      expect(statusBar({ status, cancelling: true })).toBe(statusBar({ status: "Cancelled" }));
    }
    rerender(<StatusChip status="Paused" mode="reconcile" />);
    expect(container).toHaveTextContent(/^Paused$/);
  });
});
