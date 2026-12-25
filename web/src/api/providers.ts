import { apiFetch } from "./client";
import type { ProviderCapability } from "./types";

/** GET /providers — the API-authoritative capability matrix (canBeSource/Destination/Batch, supportedAuth). */
export const listProviders = () => apiFetch<ProviderCapability[]>("/providers");
