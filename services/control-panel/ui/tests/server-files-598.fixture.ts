/** Isolated browser fixture: no production file writes or account access. */
import { createApp, h } from "vue"
import { ConfigProvider } from "ant-design-vue"
import { TooltipProvider } from "reka-ui"
import "ant-design-vue/dist/reset.css"
import "@/app/styles.css"
import type { FilesState, FileEntry } from "@/shared/api/control-panel"

if (location.hostname !== "127.0.0.1" && location.hostname !== "server-mcp-hand") throw new Error("Isolated fixture host only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return originalFetch(input, init)
  throw new Error("Unexpected synthetic fixture HTTP request")
}
const { controlPanelApi } = await import("@/shared/api/control-panel")
const { i18n } = await import("@/shared/i18n")
const { default: ServerFilesPage } = await import("@/pages/services/infrastructure/server/ServerFilesPage.vue")
const entry = (path: string, type: "file" | "directory"): FileEntry => ({ path, name: path.split("/").at(-1) || path, type, size_bytes: 123, modified_at_ns: 0 })
const initial = [entry("a", "directory"), entry("b", "directory"), entry("report.txt", "file")]
const files = new Map<string, FileEntry[]>([["", initial], ["a", [entry("a/alpha.txt", "file")]], ["b", [entry("b/beta.txt", "file")]]])
function listing(path: string): FilesState {
  const records = files.get(path) || []
  return { current_path: path, parent_path: path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : "", listing: { path, entries: [...records], count: records.length, total: records.length, offset: 0, limit: 200, truncated: false }, stats: { size_bytes: 1234, free_bytes: 1024 * 1024 }, stats_meta: { source: "fixture" } } as FilesState
}
const fixture = {
  loads: [] as string[], uploads: 0, folders: 0,
  deferA: false, releaseA: () => undefined,
  deferMkdir: false, releaseMkdir: () => undefined,
  failMkdir: false, failUpload: false, deferUpload: false, releaseUpload: () => undefined,
  lastFolder: "", lastUpload: "", lastPath: "",
  setLocale: (locale: "en" | "ru") => { i18n.global.locale.value = locale },
}
Object.assign(window, { serverFilesFixture: fixture })
controlPanelApi.files = async (path = "") => {
  fixture.loads.push(path)
  if (fixture.deferA && path === "a") await new Promise<void>(resolve => { fixture.releaseA = resolve })
  return listing(path)
}
controlPanelApi.mkdir = async (path, name) => {
  fixture.folders++; fixture.lastFolder = name; fixture.lastPath = path
  if (fixture.deferMkdir) await new Promise<void>(resolve => { fixture.releaseMkdir = resolve })
  if (fixture.failMkdir) throw new Error("Synthetic folder refusal")
  const created = entry([path, name].filter(Boolean).join("/"), "directory")
  files.set(path, [...(files.get(path) || []), created])
  return created
}
controlPanelApi.uploadFile = async (path, file) => {
  fixture.uploads++; fixture.lastUpload = file.name; fixture.lastPath = path
  if (fixture.deferUpload) await new Promise<void>(resolve => { fixture.releaseUpload = resolve })
  if (fixture.failUpload) throw new Error("Synthetic upload refusal")
  const created = entry([path, file.name].filter(Boolean).join("/"), "file")
  files.set(path, [...(files.get(path) || []), created])
  return created
}
controlPanelApi.deleteFile = async () => { throw new Error("Synthetic deletion refused") }
controlPanelApi.downloadFile = async () => { throw new Error("Synthetic download refused") }
i18n.global.locale.value = "en"
const app = createApp({ render: () => h(ConfigProvider, null, { default: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => h("main", { class: "p-3" }, h(ServerFilesPage)) }) }) })
app.use(i18n); app.mount("#app")
