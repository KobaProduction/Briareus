import { request, jsonBody, type RequestOptions } from "./transport"
import type { CommitIdentity } from "./settings"

export interface AccountRecord {
  id: string; alias: string; provider: "github" | "gitlab" | "signoz" | "coolify" | "waylane" | "grafana"; auth_type: string
  base_url: string; external_id: string | null; verify_tls: boolean; ca_cert_pem: string | null
  enabled: boolean; created_at: string; updated_at: string
  commit_identity?: CommitIdentity
}
export function isAccountRecord(value: unknown): value is AccountRecord {
  if (!value || typeof value !== "object") return false
  const record = value as Record<string, unknown>
  return ["github", "gitlab", "signoz", "coolify", "waylane", "grafana"].includes(String(record.provider))
    && ["id", "alias", "auth_type", "base_url", "created_at", "updated_at"].every(key => typeof record[key] === "string")
    && ["external_id", "ca_cert_pem"].every(key => record[key] === null || typeof record[key] === "string")
    && typeof record.enabled === "boolean" && typeof record.verify_tls === "boolean"
    && (record.commit_identity === undefined || (record.commit_identity !== null && typeof record.commit_identity === "object" && typeof (record.commit_identity as CommitIdentity).name === "string" && typeof (record.commit_identity as CommitIdentity).email === "string"))
}
export interface AccountPayload {
  alias: string; provider: AccountRecord["provider"]; auth_type: string; base_url?: string; external_id?: string
  verify_tls?: boolean; ca_cert_pem?: string; enabled?: boolean; credential?: string
  commit_identity?: CommitIdentity
}
export interface AccountCandidatePayload extends AccountPayload { account_id?: string; draft_revision: string }
export interface AccountCandidateResult { ok: true; provider: AccountRecord["provider"]; draft_revision: string; default_commit_identity?: CommitIdentity | null }

export const accountsApi = {
  accounts: (options: RequestOptions = {}, provider?: AccountRecord["provider"]): Promise<{
    accounts: AccountRecord[]; count: number; unavailable_providers?: AccountRecord["provider"][]
  }> => request(provider ? `/api/accounts?provider=${encodeURIComponent(provider)}` : "/api/accounts", {}, options),
  createAccount: (payload: AccountPayload): Promise<AccountRecord> => request("/api/accounts", { method: "POST", body: jsonBody(payload) }),
  updateAccount: (record: AccountRecord, payload: AccountPayload): Promise<AccountRecord> => request(`/api/accounts/${record.provider}/${record.id}`, { method: "PUT", body: jsonBody({ ...payload, expected_updated_at: record.updated_at }) }),
  deleteAccount: (record: AccountRecord): Promise<unknown> => request(`/api/accounts/${record.provider}/${record.id}`, { method: "DELETE" }),
  verifyAccount: (record: AccountRecord): Promise<Record<string, unknown>> => request(`/api/accounts/${record.provider}/${record.id}/verify`, { method: "POST", body: "{}" }, { notifyErrors: false }),
  verifyAccountCandidate: (payload: AccountCandidatePayload): Promise<AccountCandidateResult> => request("/api/accounts/verify-candidate", { method: "POST", body: jsonBody(payload) }, { notifyErrors: false }),
}
