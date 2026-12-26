import { render, screen } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { expect, it } from "vitest";
import { ApiError } from "../api/client";
import type { ErrorCode } from "../api/types";
import { aMigration } from "../test/fixtures";
import { ready, workmail } from "../test/wizard";
import { wayOut } from "./wayOut";

it.each<[ErrorCode, string, string]>([
  ["CONNECTION_NOT_TESTED", "Connect the destination", "/connect/to"],
  ["NO_MAILBOXES", "Choose the mailboxes", "/scope"],
])("%s leads to %s", (code, text, step) => {
  const job = aMigration({ ...ready, connections: { from: workmail, to: null } });
  render(<MemoryRouter>{wayOut(new ApiError(409, "No.", { code }), job)}</MemoryRouter>);
  expect(screen.getByRole("link", { name: text })).toHaveAttribute("href", `/migrations/${job.id}${step}`);
});
