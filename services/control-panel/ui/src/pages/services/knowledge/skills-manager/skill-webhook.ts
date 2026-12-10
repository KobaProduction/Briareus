import type { SkillWebhookInfo, SourceInfo } from "@/shared/api/skills"

/** Only an enabled, approved, unedited GitHub snapshot can auto-sync. */
export function webhookAutoUpdateEligible(source: SourceInfo): boolean {
  return source.source.kind === "github" && source.settings.enabled
    && source.revisions.some(r => r.digest === source.active && r.approved && r.parent_revision === null)
}

/** Keep the saved operator choice; new sources default to automatic updates on. */
export function initialWebhookAutoUpdate(info: SkillWebhookInfo): boolean {
  return info.auto_update_enabled ?? (info.revision === 0 || info.enabled)
}

/** A stored secret is never returned, and a user-entered replacement is not copyable. */
export function canCopyGeneratedWebhookSecret(draft: string, generated: string): boolean {
  return generated.length > 0 && draft === generated
}

/** Mirror the Hand's branch and signing-secret validation before submitting. */
export function validWebhookBranch(branch: string): boolean {
  return branch.length > 0 && branch.length <= 128
    && !branch.startsWith("/") && !branch.startsWith(".")
    && !branch.endsWith("/") && !branch.endsWith(".")
    && !branch.includes("//") && !branch.includes("..")
    && /^[A-Za-z0-9._/-]+$/.test(branch)
}

export function canSaveWebhookSettings(
  data: SkillWebhookInfo | null,
  writable: boolean,
  busy: boolean,
  branch: string,
  secret: string,
): boolean {
  return data !== null && writable && !busy && validWebhookBranch(branch)
    && (secret === "" ? data.configured : /^[\x21-\x7e]{32,256}$/.test(secret))
}
