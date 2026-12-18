/** Render the real settings page against inert, same-page settings data. */
import { createApp } from "vue"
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

const { i18n, setLocale } = await import("@/shared/i18n")
const { default: AnalyzerGPage } = await import("@/pages/services/analysis/analyzer-g/AnalyzerGPage.vue")
setLocale(locale)
createApp(AnalyzerGPage).use(i18n).mount("#app")
