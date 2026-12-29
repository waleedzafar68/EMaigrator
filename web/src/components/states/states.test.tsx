import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ErrorAlert } from "../ErrorAlert";
import { EmptyState } from "./EmptyState";
import { ErrorState } from "./ErrorState";
import { ReconnectingIndicator } from "./ReconnectingIndicator";
import { Skeleton } from "./Skeleton";

describe("global states", () => {
  it("Skeleton announces loading and is never blank", () => {
    render(<Skeleton label="Loading migrations" />);
    const el = screen.getByRole("status");
    expect(el).toHaveAttribute("aria-busy", "true");
    expect(el).toHaveAccessibleName(/loading migrations/i);
  });

  it("EmptyState shows a single primary action", () => {
    render(<EmptyState title="No migrations yet" actionLabel="Start" onAction={() => {}} />);
    expect(screen.getByRole("button", { name: /start/i })).toBeInTheDocument();
  });

  it("ErrorState retries", async () => {
    const onRetry = vi.fn();
    render(<ErrorState message="It broke" onRetry={onRetry} />);
    await userEvent.click(screen.getByRole("button", { name: /retry/i }));
    expect(onRetry).toHaveBeenCalled();
  });

  it("ErrorAlert opens its technical details, also when there is only a trace id", async () => {
    render(<ErrorAlert message="It broke" traceId="4f9c21a8" />);
    const details = screen.getByRole("button", { name: "Technical details" });
    expect(details).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(details);
    expect(details).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("alert")).toHaveTextContent("trace: 4f9c21a8");
  });

  it("ReconnectingIndicator only shows while the connection is lost, and leaves the talking to the page", () => {
    const { container, rerender } = render(<ReconnectingIndicator state="connecting" />);
    expect(container).toBeEmptyDOMElement();
    rerender(<ReconnectingIndicator state="live" />);
    expect(container).toBeEmptyDOMElement();
    rerender(<ReconnectingIndicator state="reconnecting" />);
    expect(container).toHaveTextContent("This page lost its connection to EMaigrator and is trying again. The status and the numbers may be out of date.");
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });
});
