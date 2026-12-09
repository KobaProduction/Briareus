/** Synthetic Playwright-managed session UI fixture; no real browser/admin calls. */
import { createApp, h } from "vue"
import "@/app/styles.css"
import type { BrowserManagedConfiguration, BrowserManagedSession, BrowserManagedPages } from "@/shared/api/browser"

if (location.hostname !== "127.0.0.1" && location.hostname !== "server-mcp-hand") throw new Error("Isolated fixture host only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return originalFetch(input, init)
  throw new Error("Unexpected fixture HTTP request")
}
const { controlPanelApi } = await import("@/shared/api/control-panel")
const { eventBus } = await import("@/shared/events/bus")
const { i18n } = await import("@/shared/i18n")
const { default: ManagedSessions } = await import("@/pages/services/web/playwright/settings/ManagedSessions.vue")
const { default: ConfirmationHost } = await import("@/shared/ui/ConfirmationHost.vue")
const rights = { read: true, navigate: true, interact: true, developer: false, files: false, unsafe_code: false }
const initialSession: BrowserManagedSession = { id: "bs_fixture", label: "Existing session", rights: { ...rights }, auto_connect: true, connection_armed: false, tabs: [] }
let serverPolicy: BrowserManagedConfiguration = { revision: 1, prompt_english: "Use Internal unless the user requests External.", external_mcp_url: "http://example.test:8931/mcp", session_defaults: { ...rights }, agent_session_creation_enabled: false, creation_window_until: null, sessions: [initialSession] }
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T
const fixture = {
  loads: 0, saves: 0, creations: 0, deferSave: false, releaseSave: () => undefined,
  setLocale: (locale: "en" | "ru") => { i18n.global.locale.value = locale },
  agentCreate: () => {
    const session: BrowserManagedSession = {id:`bs_agent_${++fixture.creations}`,label:"Agent created session",rights:{read:true,navigate:true,interact:true,developer:true,files:true,unsafe_code:true},auto_connect:true,connection_armed:false,tabs:[]};
    serverPolicy.sessions.push(session); serverPolicy.revision++;
    eventBus.publishMock("browser.sessions", "changed", { kind: "created", revision: serverPolicy.revision });
  },
  agentDelete: (id: string) => {
    serverPolicy.sessions = serverPolicy.sessions.filter(item => item.id !== id); serverPolicy.revision++;
    eventBus.publishMock("browser.sessions", "changed", { kind: "deleted", revision: serverPolicy.revision });
  },
}
Object.assign(window, { managedSessionsFixture: fixture })
controlPanelApi.browserManagedConfiguration = async () => { fixture.loads++; return clone(serverPolicy) }
controlPanelApi.saveBrowserManagedConfiguration = async value => {
  fixture.saves++
  if (fixture.deferSave) {
    await new Promise<void>(resolve => { fixture.releaseSave = resolve })
    fixture.releaseSave = () => undefined
  }
  serverPolicy = clone(value); serverPolicy.revision++
  return clone(serverPolicy)
}
controlPanelApi.saveBrowserCreationPolicy = async (revision, enabled) => {
  if (revision !== serverPolicy.revision) throw Error("Revision conflict")
  serverPolicy.agent_session_creation_enabled = enabled
  serverPolicy.creation_window_until = null
  serverPolicy.revision++
  eventBus.publishMock("browser.sessions", "changed", {kind:"admission",revision:serverPolicy.revision})
  return clone(serverPolicy)
}
controlPanelApi.setBrowserCreationWindow = async (revision, enabled) => {
  if (revision !== serverPolicy.revision) throw Error("Revision conflict")
  serverPolicy.creation_window_until = enabled ? Math.floor(Date.now()/1000)+300 : null
  serverPolicy.revision++
  eventBus.publishMock("browser.sessions", "changed", {kind:"admission",revision:serverPolicy.revision})
  return clone(serverPolicy)
}
controlPanelApi.browserManagedSession = async id => {
  const item = serverPolicy.sessions.find(session => session.id === id); if (!item) throw Error("Session not found"); return clone(item)
}
controlPanelApi.saveBrowserManagedSession = async (id, revision, value) => {
  if (revision !== serverPolicy.revision) throw Error("Revision conflict")
  const index = serverPolicy.sessions.findIndex(session => session.id === id); if (index < 0) throw Error("Session not found")
  serverPolicy.sessions[index] = clone(value); serverPolicy.revision++; return clone(value)
}
controlPanelApi.deleteBrowserManagedSession = async (id, revision) => {
  if (revision !== serverPolicy.revision) throw Error("Revision conflict")
  serverPolicy.sessions = serverPolicy.sessions.filter(session => session.id !== id); serverPolicy.revision++
  return { deleted: true }
}
controlPanelApi.browserManagedPages = async (): Promise<BrowserManagedPages> => ({ count: 0, pages: [] })
i18n.global.locale.value = "en"
const app = createApp({ render: () => h("main", { class: "max-w-screen-xl p-3" }, [h(ManagedSessions), h(ConfirmationHost)]) })
app.use(i18n); app.mount("#app")
