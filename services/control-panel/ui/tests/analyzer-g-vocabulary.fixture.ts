/** Render the real settings page against inert, same-page settings data. */
import { createApp } from "vue"
import type { GuidanceSelection, GuidanceUser } from "@/shared/api/settings"
import "@/app/styles.css"

const localOrigins = ["127.0.0.1", "localhost", "server-mcp-hand"]
if (!localOrigins.includes(location.hostname)) throw new Error("Private test origins only")

window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = {
  preview: true,
  telemetry: { enabled: false },
  events: { mode: "mock" },
}
const originalFetch = window.fetch.bind(window)
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin !== location.origin || url.pathname.startsWith("/api/")) {
    throw new Error("The vocabulary fixture cannot call an API")
  }
  return originalFetch(input, init)
}

const params = new URLSearchParams(location.search)
const locale = params.get("lang") === "ru" ? "ru" : "en"
type Vocabulary = "command" | "standard"
const { ControlPanelApiError } = await import("@/shared/api/error")
const { settingsApi } = await import("@/shared/api/settings")
const scenario = params.get("scenario")
let vocabulary: Vocabulary = params.get("mode") === "standard" ? "standard" : "command"
let revision = 7
settingsApi.analysisVocabulary = async () => ({ revision, vocabulary })
settingsApi.updateAnalysisVocabulary = async (update) => {
  if (scenario !== "conflict" && scenario !== "roundtrip") {
    throw new Error("The vocabulary fixture is read-only")
  }
  if (update.expected_revision !== revision || update.vocabulary === vocabulary) {
    throw new Error("Unexpected synthetic vocabulary write")
  }
  if (scenario === "conflict") {
    revision += 1 // Another simulated client saved while this page was open.
    throw new ControlPanelApiError("Raw fixture error text", "http", 409, "conflict", "fixture-409")
  }
  vocabulary = update.vocabulary
  revision += 1
  return { revision, vocabulary }
}

const profiles = new Map<string, GuidanceUser>()
const profileKey = ({ tool, operation }: GuidanceSelection) => JSON.stringify([tool || "", operation || ""])
const userFor = (selection: GuidanceSelection) => profiles.get(profileKey(selection)) ?? { revision: 0, entries: [] }
settingsApi.analysisGuidance = async (selection) => ({
  developer: {
    instructions: "Call read_skill_first before using Analyzer-G.",
    guide: "# Analyzer-G\n\nUse get_help for the exact operation schema.\n\nPersonal preferences are advisory.",
    description: selection.operation || selection.tool || null,
  },
  user: userFor(selection),
  tools: [
    { name: "read_skill_first", operations: [] },
    { name: "get_help", operations: [] },
    { name: "firmware_read", operations: ["get_firmware_guid_relations"] },
  ],
})
settingsApi.saveAnalysisGuidance = async (selection, expected, entries) => {
  const current = userFor(selection)
  if (expected !== current.revision || (scenario === "guidance-conflict" && expected === 0)) {
    profiles.set(profileKey(selection), { ...current, revision: current.revision + 1 })
    throw new ControlPanelApiError("Raw fixture conflict", "http", 409, "conflict", "fixture-409")
  }
  const user = { revision: expected + 1, entries: entries.map(entry => ({ ...entry })) }
  profiles.set(profileKey(selection), user)
  return user
}

const { i18n, setLocale } = await import("@/shared/i18n")
const { default: AnalyzerGPage } = await import("@/pages/services/analysis/analyzer-g/AnalyzerGPage.vue")
setLocale(locale)
createApp(AnalyzerGPage).use(i18n).mount("#app")
