import type { AccountRecord, accountsApi } from "@/shared/api/accounts"
import type { SignozPolicy } from "@/shared/api/settings"

type Snapshot = Awaited<ReturnType<typeof accountsApi.accounts>>

// A policy write replaces every grant. Never derive that payload from a partial list.
export function completeSignozAccounts(list: Snapshot, policy: SignozPolicy, selected?: string): boolean {
  if (list.unavailable_providers?.length || list.count !== list.accounts.length) return false
  const byId = new Map<string, AccountRecord>()
  for (const account of list.accounts) {
    if (account.provider !== "signoz" || byId.has(account.id)) return false
    byId.set(account.id, account)
  }
  if (selected && !byId.has(selected)) return false
  return policy.grants.every(grant => byId.has(grant.account_id))
}

// An account revision change revokes its previous grant. Keep other accounts intact.
export function currentSignozGrants(accounts: AccountRecord[], policy: SignozPolicy) {
  const active = new Map(accounts.filter(account => account.enabled).map(a => [a.id, a.updated_at]))
  return policy.grants
    .filter(grant => active.get(grant.account_id) === grant.account_revision)
    .map(grant => ({ ...grant }))
}
