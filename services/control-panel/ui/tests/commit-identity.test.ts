import { expect, test } from "bun:test"
import { normalizedCommitIdentity, readDefaultCommitIdentity, validCommitIdentity } from "../src/features/accounts/model/commit-identity"
import { settingsUpdatePayload } from "../src/shared/settings/payload"
import type { SettingsState } from "../src/shared/api/settings"

const flags = { local_first_guidance: true, local_git_transport_enabled: true, remote_source_mutations_enabled: false }
const empty = { name: "", email: "" }
const custom = { name: "Fixture Agent", email: "agent@example.test" }
const state: SettingsState = {
  revision: "fixture", management: { logging_enabled: true, logging_capture_payloads: false, logging_retention_days: 30, logging_max_records: 10000, maintenance_interval_minutes: 60 },
  terminal: { max_exec_timeout_seconds: 300, max_job_runtime_seconds: 600, max_concurrent_processes: 4 },
  browser: { external_enabled: false, external_mcp_url: "", call_timeout_seconds: 300, auto_disconnect_enabled: false, idle_timeout_seconds: 300, profile_dir_name: "Default", extension_token_configured: false },
  github: { ...flags, commit_identity: custom }, gitlab: { ...flags, commit_identity: empty }, analysis: {}, analysis_error: "",
}

test("commit identity is a validated atomic pair, or automatic", () => {
  expect(validCommitIdentity(empty)).toBe(true)
  expect(validCommitIdentity(custom)).toBe(true)
  expect(normalizedCommitIdentity({ name: " Fixture Agent ", email: " agent@example.test " })).toEqual(custom)
  for (const pair of [{ name: "Missing email", email: "" }, { name: "", email: custom.email }, { name: "Bad\nname", email: custom.email }, { name: "<Injected>", email: custom.email }, { name: "Valid", email: "a@b@c" }, { name: "x".repeat(257), email: custom.email }]) expect(validCommitIdentity(pair)).toBe(false)
})

test("other settings saves preserve both provider identities; explicit reset does not affect the other provider", () => {
  const unrelated = settingsUpdatePayload(state, { logging_retention_days: 90 })
  expect(unrelated.github_commit_identity).toEqual(custom)
  expect(unrelated.gitlab_commit_identity).toEqual(empty)
  const changed = settingsUpdatePayload(state, { gitlab_commit_identity: { name: "Other", email: "other@example.test" } })
  expect(changed.github_commit_identity).toEqual(custom)
  expect(changed.gitlab_commit_identity?.name).toBe("Other")
  expect(settingsUpdatePayload(state, { github_commit_identity: empty }).github_commit_identity).toEqual(empty)
  expect(() => settingsUpdatePayload(state, { github_commit_identity: undefined })).toThrow()
  const legacy = settingsUpdatePayload({ ...state, github: flags, gitlab: flags })
  expect("github_commit_identity" in legacy).toBe(false)
  expect("gitlab_commit_identity" in legacy).toBe(false)
})

import { accountDraftDirty, accountConnectionChanged } from "../src/features/accounts/model/account-draft"
import type { AccountPayload } from "../src/shared/api/accounts"
test("account identity edits are dirty but do not require new credentials", () => {
  const baseline: AccountPayload = { alias: "fixture", provider: "github", auth_type: "github_app", external_id: "123", enabled: true, credential: "", commit_identity: empty }
  const edited = { ...baseline, commit_identity: custom }
  expect(accountDraftDirty(edited, baseline)).toBe(true)
  expect(accountConnectionChanged(edited, baseline)).toBe(false)
  expect(accountDraftDirty(baseline, edited)).toBe(true)
  expect(accountConnectionChanged(baseline, edited)).toBe(false)
})

test("provider preview accepts only an actual complete identity", () => {
  expect(readDefaultCommitIdentity(custom)).toEqual(custom)
  for (const value of [undefined, null, {}, empty, { name: "Agent", email: "" }, { name: 123, email: "agent@example.test" }, { name: "Agent", email: "_private" }]) expect(readDefaultCommitIdentity(value)).toBeNull()
})
