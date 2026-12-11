/** Isolated real Skills Manager Vue screen with synthetic source/permissions data. */
import { createApp, h, ref } from "vue"
import { TooltipProvider } from "reka-ui"
import "@/app/styles.css"
import type { DelegationState, SkillFileInfo, SkillSummary, SourceInfo } from "@/shared/api/skills"

if (!["127.0.0.1", "server-mcp-hand", "10.0.38.15"].includes(location.hostname)) throw Error("Isolated fixture host only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: false, telemetry: { enabled: false }, events: { mode: "mock" } }
window.addEventListener("error", e => { const alert = document.createElement("pre"); alert.id = "fixture-startup-error"; alert.textContent = "FIXTURE_STARTUP_ERROR: " + e.message; document.body.appendChild(alert) })
window.addEventListener("unhandledrejection", e => { const alert = document.createElement("pre"); alert.id = "fixture-rejection-error"; alert.textContent = "FIXTURE_REJECTION_ERROR: " + String(e.reason); document.body.appendChild(alert) })
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return originalFetch(input, init)
  throw Error("Skills UX fixture blocks all backend and external requests")
}
const { skillsApi } = await import("@/shared/api/skills")
const { i18n } = await import("@/shared/i18n")
const { default: SkillsPage } = await import("@/pages/services/knowledge/skills-manager/SkillsManagerPage.vue")
const { default: ConfirmationHost } = await import("@/shared/ui/ConfirmationHost.vue")
const digestGithub = "a".repeat(64), digestLocal = "b".repeat(64)
const githubSource: SourceInfo = {
  source: { id: "ai-agent-workflow", kind: "github", repository: "ArthurKoba/ai-agent-workflow", marketplace_root: "" },
  generation: 10, active: digestGithub, settings: { enabled: true, disabled_packages: [], disabled_skills: [], public_skills: [], mandatory: [] },
  revisions: [{ digest: digestGithub, commit: "3".repeat(40), parent_revision: null, approved: true, packages: 1, skills: 1 }],
}
const localSource: SourceInfo = {
  source: { id: "local-library", kind: "local", repository: "", marketplace_root: "" },
  generation: 2, active: digestLocal, settings: { enabled: true, disabled_packages: [], disabled_skills: [], public_skills: [], mandatory: [] },
  revisions: [{ digest: digestLocal, commit: null, parent_revision: null, approved: true, packages: 1, skills: 1 }],
}
const summaries: Record<string, SkillSummary> = {
  "ai-agent-workflow": { source: "ai-agent-workflow", package: "arthur-koba-agents", name: "skill-authoring", description: "Create, review and validate reusable agent Skills.", package_version: "1.0.0", revision: digestGithub, commit: "3".repeat(40), parent_revision: null, public: false },
  "local-library": { source: "local-library", package: "local", name: "demo", description: "A local editable skill draft example.", package_version: "1.0.0", revision: digestLocal, commit: null, parent_revision: null, public: false },
}
const bodies: Record<string, string> = {
  "ai-agent-workflow": "---\nname: skill-authoring\ndescription: Authoring agent workflows\n---\n# Skill Authoring\nReview dependencies and regenerate packages.",
  "local-library": "---\nname: demo\ndescription: Local demo\n---\n# Local Example\nEditable only after an explicit action.",
}
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T
// The synthetic HTTP-only fixture is not a trusted origin for Web Crypto.
// Real production SHA-256 validation stays unchanged; only these two exact
// fixture bodies have precomputed, test-only digest replies.
const digests: Record<string, string> = { "ai-agent-workflow": "963d70e600ab81815d431275c430b611ca1187ab277a42047d7c0de1fd22bf46", "local-library": "7f77aeb62540e2298d11c9760dd0a4cb2be813c7baf65450ec1825ca6434d791" }
if (!crypto.subtle) Object.defineProperty(crypto, "subtle", { configurable: true, value: {
  digest: async (_algorithm: string, value: BufferSource) => {
    const text = new TextDecoder().decode(value as ArrayBuffer)
    const name = Object.keys(bodies).find(key => bodies[key] === text)
    if (!name) throw Error("Synthetic file SHA-256 mismatch")
    return Uint8Array.from(digests[name].match(/../g)!.map(byte => parseInt(byte, 16))).buffer
  },
} })
let permissions: DelegationState = {
  generation: 1,
  clients: [{ client: { id: "f".repeat(64), client_id: "chatgpt-oauth-client", display_name: "Arthur Koba" }, grants: [], updates_enabled: false }],
  events: [{ actor: "f".repeat(64), operation: "update_source", scope: { source: "ai-agent-workflow", package: null, skill: null }, at: 1796970000, target_client: null }],
}
const fixture = { loads: 0, permissionSaves: 0, setLocale: (locale: "ru" | "en") => { i18n.global.locale.value = locale }, permissionState: () => clone(permissions) }
Object.assign(window, { skillsUxFixture: fixture })
skillsApi.list = async () => { fixture.loads++; return clone([githubSource, localSource]) }
skillsApi.review = async source => [clone(summaries[source])]
skillsApi.files = async source => [{ path: "SKILL.md", size: new TextEncoder().encode(bodies[source]).length, sha256: digests[source] } satisfies SkillFileInfo]
skillsApi.read = async (source, revision, _skill, path, offset) => {
  const text = bodies[source]
  return { revision, path, sha256: digests[source], total_bytes: new TextEncoder().encode(text).length, offset, next_offset: null, encoding: "utf8", data: text }
}
skillsApi.permissions = async () => clone(permissions)
skillsApi.setPermissions = async (id, value) => {
  if (value.generation !== permissions.generation) throw Error("Synthetic revision conflict")
  fixture.permissionSaves++
  permissions = { ...permissions, generation: permissions.generation + 1, clients: permissions.clients.map(c => c.client.id === id ? { ...c, grants: clone(value.grants), updates_enabled: value.updates_enabled ?? c.updates_enabled } : c) }
  return clone(permissions)
}
skillsApi.upstream = async source => ({ generation: source.generation, commit: "3".repeat(40) })
skillsApi.webhook = async source => ({ source, repository: "ArthurKoba/ai-agent-workflow", revision: 1, configured: true, auto_update_enabled: true, enabled: true, ready: true, needs_rekey: false, branch: "main", updated_at: 1796970000, last_delivery_status: "succeeded", last_delivery_error: null, last_delivery_at: 1796970000 })
const locale = ref<"ru" | "en">("ru")
i18n.global.locale.value = "ru"
const app = createApp({ render: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => h("main", { class: "min-w-0 w-full max-w-[1440px] mx-auto p-2 sm:p-5" }, [
  h("div", { class: "mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border p-2" }, [h("strong", { class: "text-xs" }, "Skills Manager • synthetic UI fixture"), h("button", { class: "rounded border px-3 py-1 text-xs", onClick: () => { locale.value = locale.value === "ru" ? "en" : "ru"; fixture.setLocale(locale.value) } }, locale.value.toUpperCase())]),
  h(SkillsPage), h(ConfirmationHost),
]) }) })
app.config.errorHandler = (error, _, info) => {
  const alert = document.createElement("pre"); alert.id = "fixture-error"; alert.textContent = "FIXTURE_ERROR: " + String(error) + " / " + info; document.body.appendChild(alert)
}
app.use(i18n)
app.mount("#app")
