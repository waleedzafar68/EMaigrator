import { act, render } from "@testing-library/react";
import { RouterProvider } from "react-router-dom";
import { vi } from "vitest";
import type { ApiErrorBody, ErrorCode, Me } from "../api/types";
import { router } from "../app/router";

export const admin: Me = { id: "u1", tenantId: "t1", email: "admin@example.com", isAdmin: true };

export const json = (status: number, body: unknown, headers?: HeadersInit) =>
  new Response(JSON.stringify(body), { status, headers });

export const refusal = (
  status: number, code: ErrorCode, message: string, fields?: ApiErrorBody["fields"], headers?: HeadersInit,
) => json(status, { code, message, traceId: "4f9c21a8", fields }, headers);

/** Answers by "METHOD /path". A call without an answer never ends. Returns the calls, with their bodies. */
export function fakeServer(answers: Record<string, () => Response | Promise<Response>>) {
  const calls: [string, unknown][] = [];
  vi.stubGlobal("fetch", (url: string, init: RequestInit) => {
    const call = `${init.method ?? "GET"} ${url.replace("/api/v1", "")}`;
    calls.push([call, typeof init.body === "string" ? JSON.parse(init.body) : init.body]);
    return answers[call] ? Promise.resolve(answers[call]()) : new Promise(() => {});
  });
  return calls;
}

/** The whole app at this address, with the answers of `fakeServer` drawn. */
export async function open(address: string) {
  await act(() => router.navigate(address));
  return act(async () => render(<RouterProvider router={router} />));
}
