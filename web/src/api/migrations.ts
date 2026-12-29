import { apiFetch } from "./client";
import type {
  AiExplanation,
  ApproveRequest,
  AuditEntry,
  ConnectionRequest,
  ConnectionSide,
  ConnectionTestResult,
  ExplainRequest,
  JobStatus,
  MailboxProgress,
  Migration,
  MigrationMode,
  PageOf,
  PreflightPlan,
  Results,
  ScopeRequest,
  SetEndpointsRequest,
} from "./types";

// An id comes from the address bar. Encoded, it cannot lead to another route.
const at = (id: string) => `/migrations/${encodeURIComponent(id)}`;

function query(values: Record<string, string | number | boolean | undefined> = {}): string {
  const set = Object.entries(values).filter(([, value]) => value);
  return set.length ? `?${new URLSearchParams(set.map(([name, value]) => [name, String(value)]))}` : "";
}

export const createMigration = () =>
  apiFetch<Migration>("/migrations", { method: "POST" });

export const listMigrations = (q?: { status?: JobStatus; q?: string; after?: string; limit?: number }) =>
  apiFetch<PageOf<Migration>>(`/migrations${query(q)}`);

export const getMigration = (id: string, signal?: AbortSignal) => apiFetch<Migration>(at(id), { signal });
export const deleteMigration = (id: string) => apiFetch<void>(at(id), { method: "DELETE" });

export const setEndpoints = (id: string, body: SetEndpointsRequest) =>
  apiFetch<Migration>(`${at(id)}/endpoints`, { method: "PATCH", body: JSON.stringify(body) });

export const setMode = (id: string, mode: MigrationMode) =>
  apiFetch<Migration>(`${at(id)}/mode`, { method: "PATCH", body: JSON.stringify({ mode }) });

export const putConnection = (id: string, side: ConnectionSide, body: ConnectionRequest) =>
  apiFetch<Migration>(`${at(id)}/connection/${side}`, { method: "PUT", body: JSON.stringify(body) });

export const testConnection = (id: string, side: ConnectionSide) =>
  apiFetch<ConnectionTestResult>(`${at(id)}/connection/${side}/test`, { method: "POST" });

/** A form has the part `file` (CSV) and may have the part `scope` (a `ScopeRequest` as JSON). */
export const putScope = (id: string, body: ScopeRequest | FormData) =>
  apiFetch<Migration>(`${at(id)}/scope`, {
    method: "PUT",
    body: body instanceof FormData ? body : JSON.stringify(body),
  });

export const startPreflight = (id: string) => apiFetch<void>(`${at(id)}/preflight`, { method: "POST" });
export const getPreflight = (id: string) => apiFetch<PreflightPlan>(`${at(id)}/preflight`);

export const approve = (id: string, body: ApproveRequest) =>
  apiFetch<Migration>(`${at(id)}/approve`, { method: "POST", body: JSON.stringify(body) });

export const pause = (id: string) => apiFetch<Migration>(`${at(id)}/pause`, { method: "POST" });
export const resume = (id: string) => apiFetch<Migration>(`${at(id)}/resume`, { method: "POST" });
export const cancel = (id: string) => apiFetch<Migration>(`${at(id)}/cancel`, { method: "POST" });
export const rerun = (id: string) => apiFetch<Migration>(`${at(id)}/rerun`, { method: "POST" });
export const reconcile = (id: string) => apiFetch<Migration>(`${at(id)}/reconcile`, { method: "POST" });

export const getMailboxes = (id: string) => apiFetch<MailboxProgress[]>(`${at(id)}/mailboxes`);
export const getResults = (id: string) => apiFetch<Results>(`${at(id)}/results`);
export const explain = (id: string, body: ExplainRequest) =>
  apiFetch<AiExplanation>(`${at(id)}/explain`, { method: "POST", body: JSON.stringify(body) });
export const getAudit = (
  id: string,
  q?: { q?: string; failuresOnly?: boolean; mailboxId?: string; after?: string; limit?: number },
  signal?: AbortSignal,
) => apiFetch<PageOf<AuditEntry>>(`${at(id)}/audit${query(q)}`, { signal });
export const reportUrl = (id: string, format: "csv" | "pdf") => `/api/v1${at(id)}/report?format=${format}`;
export const deleteData = (id: string) => apiFetch<void>(`${at(id)}/data`, { method: "DELETE" });
