import { expect, test } from "bun:test"
import type { SkillWebhookInfo, SourceInfo } from "../src/shared/api/skills"
import { canCopyGeneratedWebhookSecret, canSaveWebhookSettings, initialWebhookAutoUpdate, webhookAutoUpdateEligible, validWebhookBranch } from "../src/pages/services/knowledge/skills-manager/skill-webhook"

const source: SourceInfo = {
  source: { id: "ai-agent-workflow", kind: "github", repository: "KobaProduction/ai-agent-workflow", marketplace_root: "" },
  generation: 4,
  active: "active-import",
  settings: { enabled: true, disabled_packages: [], disabled_skills: [], public_skills: [], mandatory: [] },
  revisions: [{ digest: "active-import", commit: "a".repeat(40), parent_revision: null, approved: true, packages: 1, skills: 1 }],
}
const config: SkillWebhookInfo = {
  source: source.source.id,
  repository: source.source.repository,
  revision: 0,
  configured: false,
  auto_update_enabled: true,
  enabled: false,
  ready: false,
  needs_rekey: false,
  branch: "",
  updated_at: 0,
  last_delivery_status: null,
  last_delivery_error: null,
  last_delivery_at: null,
}
const generatedSecret = "a".repeat(64)

test("only freshly generated unsaved secrets are copyable", () => {
  expect(canCopyGeneratedWebhookSecret(generatedSecret, generatedSecret)).toBe(true)
  expect(canCopyGeneratedWebhookSecret(generatedSecret, "")).toBe(false)
  expect(canCopyGeneratedWebhookSecret("", generatedSecret)).toBe(false)
  expect(canCopyGeneratedWebhookSecret(generatedSecret + "edited", generatedSecret)).toBe(false)
  // After saving the draft, both values are cleared; a stored secret has no readable value.
  expect(canCopyGeneratedWebhookSecret("", "")).toBe(false)
})

test("automatic updates default on, preserve existing choice, and distinguish readiness", () => {
  expect(initialWebhookAutoUpdate(config)).toBe(true)
  expect(initialWebhookAutoUpdate({ ...config, auto_update_enabled: false, configured: true, revision: 1 })).toBe(false)
  expect(initialWebhookAutoUpdate({ ...config, auto_update_enabled: true, configured: true, revision: 1, ready: false })).toBe(true)
  expect(initialWebhookAutoUpdate({ ...config, auto_update_enabled: undefined, configured: false, revision: 0 })).toBe(true)
  expect(initialWebhookAutoUpdate({ ...config, auto_update_enabled: undefined, configured: true, enabled: false, revision: 1 })).toBe(false)
})

test("webhook secret can be saved before activation without misleadingly enabling updates", () => {
  expect(webhookAutoUpdateEligible(source)).toBe(true)
  expect(canSaveWebhookSettings(config, true, false, "main", generatedSecret)).toBe(true)
  expect(canSaveWebhookSettings(config, true, false, "main", "")).toBe(false)
  expect(canSaveWebhookSettings({ ...config, configured: true }, true, false, "main", "")).toBe(true)
  expect(canSaveWebhookSettings({ ...config, needs_rekey: true }, true, false, "main", "")).toBe(false)
  expect(canSaveWebhookSettings(config, true, true, "main", generatedSecret)).toBe(false)
  expect(canSaveWebhookSettings(config, false, false, "main", generatedSecret)).toBe(false)
  expect(canSaveWebhookSettings(null, true, false, "main", generatedSecret)).toBe(false)

  const disabled = { ...source, settings: { ...source.settings, enabled: false } }
  expect(webhookAutoUpdateEligible(disabled)).toBe(false)
  expect(canSaveWebhookSettings(config, true, false, "main", generatedSecret)).toBe(true)
  const edited = { ...source, revisions: [{ ...source.revisions[0]!, parent_revision: "previous" }] }
  expect(webhookAutoUpdateEligible(edited)).toBe(false)
  expect(webhookAutoUpdateEligible({ ...source, active: null })).toBe(false)
  expect(webhookAutoUpdateEligible({ ...source, revisions: [{ ...source.revisions[0]!, approved: false }] })).toBe(false)
})

test("webhook branch and secret are validated before submission", () => {
  for (const branch of ["main", "release/v1.1", "feature_name-2"]) {
    expect(validWebhookBranch(branch)).toBe(true)
    expect(canSaveWebhookSettings(config, true, false, branch, generatedSecret)).toBe(true)
  }
  for (const branch of ["", "/main", ".main", "main/", "main.", "feature//bad", "feature..bad", "refs/heads/main?x=1", "space branch"]) {
    expect(validWebhookBranch(branch)).toBe(false)
    expect(canSaveWebhookSettings(config, true, false, branch, generatedSecret)).toBe(false)
  }
  for (const secret of ["a".repeat(31), "a".repeat(257), "a".repeat(32) + " ", "a".repeat(32) + "\n", "a".repeat(32) + "я"]) {
    expect(canSaveWebhookSettings(config, true, false, "main", secret)).toBe(false)
  }
})
