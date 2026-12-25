import { apiFetch } from "./client";
import type {
  InviteRequest,
  InviteResponse,
  LoginRequest,
  Me,
  RegisterRequest,
  ResetConfirm,
  ResetRequest,
} from "./types";

/** Needs a setup or invite code. The answer sets the HttpOnly cookie, so the person is signed in. */
export const register = (body: RegisterRequest) =>
  apiFetch<Me>("/auth/register", { method: "POST", body: JSON.stringify(body) });

/** POST /auth/login — on success the API sets the HttpOnly auth cookie used by every later call. */
export const login = (body: LoginRequest) =>
  apiFetch<Me>("/auth/login", { method: "POST", body: JSON.stringify(body) });

/** POST /auth/logout — clears the HttpOnly auth cookie (API answers 204). */
export const logout = () => apiFetch<void>("/auth/logout", { method: "POST" });

export const getMe = (signal?: AbortSignal) => apiFetch<Me>("/auth/me", { signal });

export const invite = (body: InviteRequest) =>
  apiFetch<InviteResponse>("/auth/invites", { method: "POST", body: JSON.stringify(body) });

export const requestReset = (body: ResetRequest) =>
  apiFetch<void>("/auth/reset-request", { method: "POST", body: JSON.stringify(body) });

export const resetPassword = (body: ResetConfirm) =>
  apiFetch<void>("/auth/reset", { method: "POST", body: JSON.stringify(body) });
