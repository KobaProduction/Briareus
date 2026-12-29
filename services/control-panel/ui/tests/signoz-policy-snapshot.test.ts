import { expect, test } from "bun:test"
import type { AccountRecord } from "../src/shared/api/accounts"
import { completeSignozAccounts, currentSignozGrants } from "../src/features/signoz-policy/snapshot"

const record: AccountRecord = {
  id: "one", alias: "test", provider: "signoz", auth_type: "signoz_api_key",
  base_url: "https://example.test", external_id: null, enabled: true, verify_tls: true,
  ca_cert_pem: null, created_at: "2026-01-01", updated_at: "2026-01-02",
}
const policy = { revision: 1, grants: [
  { account_id: record.id, account_revision: record.updated_at, test_notifications_enabled: true },
] }

test("an unavailable SigNoz owner must not turn a verified policy into a grant deletion", () => {
  expect(completeSignozAccounts({ count: 0, accounts: [], unavailable_providers: ["signoz"] }, policy)).toBe(false)
  expect(completeSignozAccounts({ count: 0, accounts: [] }, policy)).toBe(false)
  expect(completeSignozAccounts({ count: 2, accounts: [record] }, policy)).toBe(false)
  expect(completeSignozAccounts({ count: 1, accounts: [{ ...record, id: "other" }] }, policy)).toBe(false)
  expect(completeSignozAccounts({ count: 1, accounts: [record] }, policy, "missing")).toBe(false)
  expect(completeSignozAccounts({ count: 1, accounts: [record] }, policy, record.id)).toBe(true)
})

test("rotating or disabling one SigNoz account leaves the other editable without transferring grants", () => {
  const second = { ...record, id: "two" }
  const retained = { account_id: second.id, account_revision: second.updated_at, test_notifications_enabled: true }
  const saved = { revision: 3, grants: [...policy.grants, retained] }
  for (const changed of [{ ...record, updated_at: "2026-01-03" }, { ...record, enabled: false }]) {
    const accounts = [changed, second]
    expect(completeSignozAccounts({ count: 2, accounts }, saved, second.id)).toBe(true)
    const draft = currentSignozGrants(accounts, saved)
    expect(draft).toEqual([retained])
    draft[0]!.test_notifications_enabled = false
    expect(saved.grants).toHaveLength(2)
    expect(retained.test_notifications_enabled).toBe(true)
  }
})
