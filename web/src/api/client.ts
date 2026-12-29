import type { ApiErrorBody, ErrorCode, JobStatus } from "./types";

/** A refusal, in the server's own words. Status 0: the server could not be reached. */
export class ApiError extends Error {
  readonly code: ErrorCode | null = null;
  readonly traceId: string | null = null;
  readonly fields: Record<string, string[]> = {};
  /** With INVALID_STATE. */
  readonly jobStatus: JobStatus | null = null;
  /** Seconds. */
  readonly retryAfter: number | null = null;

  constructor(
    readonly status: number,
    message: string,
    more: Partial<Pick<ApiError, "code" | "traceId" | "fields" | "jobStatus" | "retryAfter">> = {},
  ) {
    super(message);
    this.name = "ApiError";
    Object.assign(this, more);
  }
}

const BASE = "/api/v1";
/** The server ends its longest work after 3 minutes and says so. */
const LIMIT = 190_000;

let onUnauthorized: (() => void) | null = null;

/**
 * Register a callback fired whenever the API answers 401 (e.g. redirect to the login page).
 * The rejection is still thrown so individual callers can handle it too.
 */
export function setUnauthorizedHandler(handler: (() => void) | null): void {
  onUnauthorized = handler;
}

export async function apiFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
  let res: Response;
  let text: string;
  try {
    res = await fetch(`${BASE}${path}`, {
      ...init,
      // Browsers before 2024 have no `any`: there a request that can be dropped has no limit.
      signal: init.signal && AbortSignal.any ? AbortSignal.any([init.signal, AbortSignal.timeout(LIMIT)]) : (init.signal ?? AbortSignal.timeout(LIMIT)),
      credentials: "include", // httpOnly auth cookie; no token in localStorage
      headers: {
        // The browser names the type of a FormData itself, because only it knows the boundary.
        ...(typeof init.body === "string" ? { "Content-Type": "application/json" } : {}),
        ...init.headers,
      },
    });
    text = await res.text();
  } catch (error) {
    if (init.signal?.aborted) throw error;
    throw new ApiError(0, "The server cannot be reached.");
  }
  if (res.status === 401) onUnauthorized?.();
  let body: unknown;
  try {
    if (res.ok) return (hasNoBody(res.status) && !text ? undefined : JSON.parse(text)) as T;
    body = JSON.parse(text);
  } catch {
    // No JSON, so not from our server. `body` stays undefined.
  }
  const waits = Number(res.headers.get("Retry-After"));
  const retryAfter = waits > 0 ? waits : null;
  if (!isErrorBody(body)) {
    throw new ApiError(res.status, `The server gave an answer we cannot read (${res.status}).`, {
      traceId: res.headers.get("X-Trace-Id"),
      retryAfter,
    });
  }
  const { code, message, traceId, fields = {}, status: jobStatus = null } = body;
  throw new ApiError(res.status, message, { code, traceId, fields, jobStatus, retryAfter });
}

const hasNoBody = (status: number) => status === 202 || status === 204;

function isErrorBody(body: unknown): body is ApiErrorBody {
  const { code, message, traceId } = (body ?? {}) as Partial<ApiErrorBody>;
  return [code, message, traceId].every((part) => typeof part === "string");
}
