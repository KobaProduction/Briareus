import type { CommitIdentity, SettingsState } from "@/shared/api/settings"

export interface SettingsUpdatePayload {
  expected_revision: string
  logging_enabled: boolean
  logging_capture_payloads: boolean
  logging_retention_days: number
  logging_max_records: number
  maintenance_interval_minutes: number
  terminal_max_concurrent_processes: number
  terminal_max_exec_timeout_seconds: number
  terminal_max_job_runtime_seconds: number
  browser_external_enabled: boolean
  browser_external_mcp_url: string
  browser_call_timeout_seconds: number
  browser_auto_disconnect_enabled: boolean
  browser_idle_timeout_seconds: number
  browser_profile_dir_name: string
  browser_extension_token: string
  browser_clear_extension_token: boolean
  github_local_first_guidance: boolean
  github_local_git_transport_enabled: boolean
  github_remote_source_mutations_enabled: boolean
  github_commit_identity?: CommitIdentity
  gitlab_local_first_guidance: boolean
  gitlab_local_git_transport_enabled: boolean
  gitlab_remote_source_mutations_enabled: boolean
  gitlab_commit_identity?: CommitIdentity
  reverse_idle_timeout_seconds: number
}

export class IncompleteSettingsSnapshotError extends Error {
  constructor() {
    super("A complete version-control policy snapshot is required before saving settings")
    this.name = "IncompleteSettingsSnapshotError"
  }
}

export function settingsUpdatePayload(state: SettingsState, overrides: Partial<SettingsUpdatePayload> = {}): SettingsUpdatePayload {
  const githubPolicy = state.github
  const gitlabPolicy = state.gitlab
  // Never invent version-control policy values: unrelated settings saves must round-trip both
  // provider snapshots exactly as the server returned them.
  const policies = [githubPolicy, gitlabPolicy]
  if (policies.some(policy => !policy || [policy.local_first_guidance, policy.local_git_transport_enabled, policy.remote_source_mutations_enabled].some(value => typeof value !== "boolean"))) {
    throw new IncompleteSettingsSnapshotError()
  }
  const payload: SettingsUpdatePayload = {
    expected_revision: state.revision,
    logging_enabled: state.management.logging_enabled,
    logging_capture_payloads: state.management.logging_capture_payloads,
    logging_retention_days: state.management.logging_retention_days,
    logging_max_records: state.management.logging_max_records,
    maintenance_interval_minutes: state.management.maintenance_interval_minutes,
    terminal_max_concurrent_processes: state.terminal.max_concurrent_processes ?? 16,
    terminal_max_exec_timeout_seconds: state.terminal.max_exec_timeout_seconds,
    terminal_max_job_runtime_seconds: state.terminal.max_job_runtime_seconds,
    browser_external_enabled: state.browser.external_enabled,
    browser_external_mcp_url: state.browser.external_mcp_url,
    browser_call_timeout_seconds: state.browser.call_timeout_seconds,
    browser_auto_disconnect_enabled: state.browser.auto_disconnect_enabled,
    browser_idle_timeout_seconds: state.browser.idle_timeout_seconds,
    browser_profile_dir_name: state.browser.profile_dir_name,
    browser_extension_token: "",
    browser_clear_extension_token: false,
    github_local_first_guidance: githubPolicy.local_first_guidance,
    github_local_git_transport_enabled: githubPolicy.local_git_transport_enabled,
    github_remote_source_mutations_enabled: githubPolicy.remote_source_mutations_enabled,
    ...(githubPolicy.commit_identity !== undefined ? { github_commit_identity: { ...githubPolicy.commit_identity } } : {}),
    gitlab_local_first_guidance: gitlabPolicy.local_first_guidance,
    gitlab_local_git_transport_enabled: gitlabPolicy.local_git_transport_enabled,
    gitlab_remote_source_mutations_enabled: gitlabPolicy.remote_source_mutations_enabled,
    ...(gitlabPolicy.commit_identity !== undefined ? { gitlab_commit_identity: { ...gitlabPolicy.commit_identity } } : {}),
    reverse_idle_timeout_seconds: Number(state.analysis.idle_timeout_seconds ?? 900),
    ...overrides,
  }
  // Partial<T> permits undefined; do not let a caller erase a required flag.
  const requiredPolicyFlags = [
    payload.github_local_first_guidance,
    payload.github_local_git_transport_enabled,
    payload.github_remote_source_mutations_enabled,
    payload.gitlab_local_first_guidance,
    payload.gitlab_local_git_transport_enabled,
    payload.gitlab_remote_source_mutations_enabled,
  ]
  if (requiredPolicyFlags.some(value => typeof value !== "boolean")) {
    throw new IncompleteSettingsSnapshotError()
  }
  for (const provider of ["github", "gitlab"] as const) {
    const key = `${provider}_commit_identity` as const
    const value = payload[key]
    if (state[provider].commit_identity !== undefined || value !== undefined) {
      if (!value || typeof value.name !== "string" || typeof value.email !== "string") {
        throw new IncompleteSettingsSnapshotError()
      }
    }
  }
  return payload
}
