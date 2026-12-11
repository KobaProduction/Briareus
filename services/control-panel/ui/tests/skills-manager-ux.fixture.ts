/** Isolated real Vue Skills catalog with synthetic data; never calls production. */
import { createApp, h, ref } from "vue"
import { TooltipProvider } from "reka-ui"
import "@/app/styles.css"
import type { SkillSummary, SourceInfo, SourceSpec } from "@/shared/api/skills"

if (!["127.0.0.1", "server-mcp-hand", "10.0.38.15"].includes(location.hostname)) throw Error("Synthetic Skills fixture host only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: false, telemetry: { enabled: false }, events: { mode: "mock" } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return originalFetch(input, init)
  throw Error("Synthetic Skills fixture refuses backend requests")
}
const { skillsApi } = await import("@/shared/api/skills")
const { i18n } = await import("@/shared/i18n")
const { default: SkillsPage } = await import("@/pages/services/knowledge/skills-manager/SkillsManagerPage.vue")
const { default: ConfirmationHost } = await import("@/shared/ui/ConfirmationHost.vue")
const revision = "a".repeat(64)
const activeSettings = { enabled: true, disabled_packages: [] as string[], disabled_skills: [] as string[], mandatory: [], public_skills: [] }
let sources: SourceInfo[] = [
  { source: { id: "ai-agent-workflow", kind: "github", repository: "ArthurKoba/ai-agent-workflow", marketplace_root: "" },
    generation: 10, active: revision, settings: { ...activeSettings },
    revisions: [{ digest: revision, commit: "3".repeat(40), parent_revision: null, approved: true, packages: 2, skills: 3 }] },
  { source: { id: "local-library", kind: "local", repository: "", marketplace_root: "" },
    generation: 2, active: "b".repeat(64), settings: { ...activeSettings },
    revisions: [{ digest: "b".repeat(64), commit: null, parent_revision: null, approved: true, packages: 1, skills: 1 }] },
]
const skills: Record<string, SkillSummary[]> = {
  "ai-agent-workflow": [
    { source: "ai-agent-workflow", package: "agent-tools", name: "skill-authoring", description: "Author and validate reusable agent workflows.", package_version: "1", revision, commit: "3".repeat(40), parent_revision: null, public: false },
    { source: "ai-agent-workflow", package: "agent-tools", name: "interface-review", description: "Review interface design on mobile and desktop.", package_version: "1", revision, commit: "3".repeat(40), parent_revision: null, public: false },
    { source: "ai-agent-workflow", package: "system-notes", name: "deployment", description: "Deployment safety checks.", package_version: "1", revision, commit: "3".repeat(40), parent_revision: null, public: false },
  ],
  "local-library": [{ source: "local-library", package: "local", name: "legacy", description: "Existing local skill is preserved but cannot be edited.", package_version: "1", revision: "b".repeat(64), commit: null, parent_revision: null, public: false }],
}
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T
const fixture = { loads: 0, imports: 0, changes: 0, syncs: 0, setLocale: (locale: "ru" | "en") => { i18n.global.locale.value = locale }, snapshot: () => clone(sources) }
Object.assign(window, { skillsUxFixture: fixture })
skillsApi.list = async () => { fixture.loads++; return clone(sources) }
skillsApi.review = async source => clone(skills[source] ?? [])
skillsApi.create = async (spec: SourceSpec) => {
  const item: SourceInfo = { source: clone(spec), generation: 0, active: null, settings: { ...activeSettings, enabled: false }, revisions: [] }
  sources.push(item); return clone(item)
}
skillsApi.importGithub = async source => {
  fixture.imports++
  const next = { ...source, generation: source.generation + 3, active: revision, settings: { ...source.settings, enabled: true },
    revisions: [{ digest: revision, commit: "3".repeat(40), parent_revision: null, approved: true, packages: 2, skills: 3 }] }
  sources = sources.map(item => item.source.id === source.source.id ? next : item)
  skills[source.source.id] = clone(skills["ai-agent-workflow"])
  return clone(next)
}
skillsApi.sync = async source => { fixture.syncs++; return clone(source) }
skillsApi.visibility = async (source, target, enabled) => {
  fixture.changes++
  const settings = clone(source.settings)
  if (target.kind === "source") settings.enabled = enabled
  if (target.kind === "package") settings.disabled_packages = enabled ? settings.disabled_packages.filter(x => x !== target.package) : [...settings.disabled_packages, target.package]
  if (target.kind === "skill") { const key = `${target.package}/${target.name}`; settings.disabled_skills = enabled ? settings.disabled_skills.filter(x => x !== key) : [...settings.disabled_skills, key] }
  const next = { ...source, settings, generation: source.generation + 1 }
  sources = sources.map(item => item.source.id === source.source.id ? next : item)
  return clone(next)
}
let pollInterval = 60
let pollRevision = 1
skillsApi.polling = async source => ({ source, revision: pollRevision, interval_minutes: pollInterval, next_check_at: 1796973600, last_checked_at: 1796970000, last_status: "unchanged" })
skillsApi.configurePolling = async (source, input) => { pollInterval = input.interval_minutes; pollRevision++; return { source, revision: pollRevision, interval_minutes: pollInterval, next_check_at: 0, last_checked_at: 1796970000, last_status: "unchanged" } }
skillsApi.webhook = async source => ({ source, repository: "ArthurKoba/ai-agent-workflow", revision: 1, configured: true, auto_update_enabled: true, enabled: true, ready: true, needs_rekey: false, branch: "main", updated_at: 1796970000, last_delivery_status: "succeeded", last_delivery_error: null, last_delivery_at: 1796970000 })
const locale = ref<"ru" | "en">("ru")
i18n.global.locale.value = "ru"
const app = createApp({ render: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => h("main", { class: "min-w-0 w-full max-w-[1440px] mx-auto p-2 sm:p-5" }, [
  h("div", { class: "mb-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border p-2" }, [h("strong", { class: "text-xs" }, "Skills Manager · synthetic UI fixture"), h("button", { class: "rounded border px-3 py-1 text-xs", onClick: () => { locale.value = locale.value === "ru" ? "en" : "ru"; fixture.setLocale(locale.value) } }, locale.value.toUpperCase())]),
  h(SkillsPage), h(ConfirmationHost),
]) }) })
app.config.errorHandler = (error, _, info) => {
  const alert = document.createElement("pre"); alert.id = "fixture-error"; alert.textContent = "FIXTURE_ERROR: " + String(error) + " / " + info; document.body.appendChild(alert)
}
app.use(i18n)
app.mount("#app")
