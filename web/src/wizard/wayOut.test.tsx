import { render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { expect, it } from "vitest";
import { ApiError } from "../api/client";
import type { ErrorCode } from "../api/types";
import { aMigration } from "../test/fixtures";
import { ready, workmail } from "../test/wizard";
import { wayOut } from "./wayOut";

it("leads to the passwords when both connections are ready but a mailbox of the batch lost its own", () => {
  const job = aMigration({ ...ready, isBatch: true });
  const refused = new ApiError(409, "No.", { code: "CONNECTION_NOT_TESTED" });
  render(<MemoryRouter>{wayOut(refused, job)}{wayOut(refused, { ...job, connections: { ...job.connections, to: null } })}</MemoryRouter>);
  expect(screen.getAllByRole("link").map((link) => [link.textContent, link.getAttribute("href")])).toEqual([
    ["Type the passwords of the mailboxes", `/migrations/${job.id}/scope`], ["Connect the destination", `/migrations/${job.id}/connect/to`],
  ]);
});

it.each<[ErrorCode, string, string]>([
  ["CONNECTION_NOT_TESTED", "Connect the destination", "/connect/to"],
  ["NO_MAILBOXES", "Choose the mailboxes", "/scope"],
])("%s leads to %s", (code, text, step) => {
  const job = aMigration({ ...ready, connections: { from: workmail, to: null } });
  render(<MemoryRouter>{wayOut(new ApiError(409, "No.", { code }), job)}</MemoryRouter>);
  expect(screen.getByRole("link", { name: text })).toHaveAttribute("href", `/migrations/${job.id}${step}`);
});
