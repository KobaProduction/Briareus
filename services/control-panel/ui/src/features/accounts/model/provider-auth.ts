import type { AccountPayload, AccountRecord } from "@/shared/api/accounts"

export const providerAuthTypes = {
  github: ["github_token", "github_app"],
  gitlab: ["private_token", "bearer", "job_token"],
  grafana: ["grafana_service_token"],
  signoz: ["signoz_api_key"],
  waylane: ["waylane_api_key"],
  coolify: ["coolify_api_token"],
} satisfies Record<AccountRecord["provider"], string[]>

export const maxPrivateKeyBytes = 64 * 1024

export function usesGitHubPrivateKey(form: Pick<AccountPayload, "provider" | "auth_type">): boolean {
  return form.provider === "github" && form.auth_type === "github_app"
}

export function normalizePrivateKey(value: string): string {
  return value.trim().replace(/\\n/g, "\n").replace(/\r\n/g, "\n")
}

export function validPrivateKey(value: string): boolean {
  const key = normalizePrivateKey(value)
  if (new TextEncoder().encode(key).length > maxPrivateKeyBytes) return false
  return /^-----BEGIN (RSA PRIVATE KEY|PRIVATE KEY)-----\n[A-Za-z0-9+/=\n]+\n-----END \1-----$/.test(key)
}

export function requiresReplacementCredential(form: AccountPayload, baseline: AccountPayload | null): boolean {
  return !baseline || form.provider !== baseline.provider || form.auth_type !== baseline.auth_type
    || ((usesGitHubPrivateKey(form) || form.provider === "waylane") && (form.external_id ?? "").trim() !== (baseline.external_id ?? "").trim())
}

export function credentialInputError(form: AccountPayload, replacementRequired: boolean): string {
  const credential = form.credential?.trim() ?? ""
  if (usesGitHubPrivateKey(form) && !/^[1-9]\d*$/.test((form.external_id ?? "").trim())) return "accounts.invalidAppId"
  if (form.provider === "waylane" && form.external_id?.trim() && !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(form.external_id.trim())) return "waylane.invalidUuid"
  if (!credential) return replacementRequired ? "accounts.credentialRequired" : ""
  if (usesGitHubPrivateKey(form) && !validPrivateKey(credential)) return "accounts.invalidPrivateKey"
  return ""
}

export function credentialLabel(form: Pick<AccountPayload, "provider" | "auth_type">): string {
  if (usesGitHubPrivateKey(form)) return "accounts.privateKey"
  switch (form.auth_type) {
    case "github_token": return "accounts.githubAccessToken"
    case "private_token": return "accounts.accessToken"
    case "bearer": return "accounts.bearerToken"
    case "job_token": return "accounts.jobToken"
    case "waylane_api_key":
    case "signoz_api_key": return "accounts.apiKey"
    default: return "accounts.accessToken"
  }
}
