import { apiFetch } from "./client";
import type {
  InviteRequest,
  InviteResponse,
  LoginRequest,
  Me,
  People,
  Person,
  RegisterRequest,
  ResetConfirm,
  ResetRequest,
  SetAdminRequest,
} from "./types";

/** Needs a setup or invite code. The answer sets the HttpOnly cookie, so the person is signed in. */
export const register = (body: RegisterRequest) =>
  apiFetch<Me>("/auth/register", { method: "POST", body: JSON.stringify(body) });

/** POST /auth/login — on success the API sets the HttpOnly auth cookie used by every later call. */
export const login = (body: LoginRequest) =>
  apiFetch<Me>("/auth/login", { method: "POST", body: JSON.stringify(body) });

/** POST /auth/logout — clears the HttpOnly auth cookie (API answers 204). */
export const logout = () => apiFetch<void>("/auth/logout", { method: "POST" });

/** Numbers of questions: the last one that went out, and the last one whose answer was taken. */
let asked = 0;
let taken = 0;
let tell: ((me: Me) => void) | null = null;

export async function getMe(signal?: AbortSignal): Promise<Me> {
  const number = ++asked;
  const me = await apiFetch<Me>("/auth/me", { signal });
  if (number > taken) {
    taken = number;
    tell?.(me);
  }
  return me;
}

/** Hears every answer of `getMe`, whoever asked, but none that is older than the last one or than this call. Returns "end". */
export function onMe(take: (me: Me) => void): () => void {
  taken = asked;
  tell = take;
  return () => { tell = null; };
}

export const invite = (body: InviteRequest) =>
  apiFetch<InviteResponse>("/auth/invites", { method: "POST", body: JSON.stringify(body) });

export const listPeople = () => apiFetch<People>("/people");

export const setAdmin = (id: string, body: SetAdminRequest) =>
  apiFetch<Person>(`/people/${id}`, { method: "PATCH", body: JSON.stringify(body) });

/** Signs the person out and ends every link that was made for them. */
export const removePerson = (id: string) => apiFetch<void>(`/people/${id}`, { method: "DELETE" });

export const requestReset = (body: ResetRequest) =>
  apiFetch<void>("/auth/reset-request", { method: "POST", body: JSON.stringify(body) });

export const resetPassword = (body: ResetConfirm) =>
  apiFetch<void>("/auth/reset", { method: "POST", body: JSON.stringify(body) });
