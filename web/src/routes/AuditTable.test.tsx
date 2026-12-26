import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { AuditEntry } from "../api/types";
import { AuditTable } from "./AuditTable";

const entry: AuditEntry = {
  id: "1", mailboxId: "b1", messageId: null, sizeBytes: null, error: null, status: "Migrated",
  subject: "Re: invoice 4521", date: "2024-03-12T00:00:00Z", sourceFolder: ["Archive", "2024"], destFolder: ["Archive", "2024"],
};
const entries: AuditEntry[] = [
  entry,
  { ...entry, id: "2", subject: "<script>alert('xss')</script>", date: null, status: "Skipped" },
];

describe("AuditTable", () => {
  it("renders subjects as escaped text, never as HTML", () => {
    const { container } = render(<AuditTable entries={entries} />);
    expect(screen.getByText("Re: invoice 4521")).toBeInTheDocument();
    expect(screen.getByText("<script>alert('xss')</script>")).toBeInTheDocument();
    expect(container.querySelector("script")).toBeNull();
  });

  it("joins a folder path with slashes and shows every status of the server", () => {
    const all = ["Pending", "Writing", "Migrated", "Skipped", "Failed"] as const;
    render(<AuditTable entries={all.map((status, i) => ({ ...entry, id: String(i), status }))} />);
    expect(screen.getAllByText("Archive/2024")).toHaveLength(5);
    for (const status of all) expect(screen.getByText(status.toLowerCase())).toBeInTheDocument();
    // On a narrow screen it scrolls by itself, also by keyboard.
    expect(screen.getByRole("region", { name: "Audit log" })).toHaveAttribute("tabindex", "0");
  });
});
