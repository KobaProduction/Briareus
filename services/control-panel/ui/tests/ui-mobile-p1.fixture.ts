/** Synthetic, private-network-only visual regression fixture for #600. Never bundled in the production UI. */
import { createApp, h, ref, reactive, nextTick, defineAsyncComponent } from "vue"
import { TooltipProvider } from "reka-ui"
import { ConfigProvider } from "ant-design-vue"
import { panelPinia } from "@/shared/state/pinia"
import { useServiceCatalog } from "@/shared/services/store"
import { controlPanelApi, type FilesState, type FileEntry } from "@/shared/api/control-panel"
import { uiPreferences } from "@/shared/lib/preferences"
import { setLocale, i18n } from "@/shared/i18n"
import "ant-design-vue/dist/reset.css"
import "@/app/styles.css"

const params = new URLSearchParams(location.search)
if (!["127.0.0.1", "localhost", "server-mcp-hand"].includes(location.hostname)) {
  throw new Error("The mobile UI fixture is restricted to the private test origin")
}
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = {
  preview: true,
  telemetry: { enabled: false },
  events: { mode: "mock" },
}
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const request = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (request.origin !== location.origin || request.pathname.startsWith("/api/")) {
    throw new Error("Network operations are forbidden in the mobile UI fixture")
  }
  return originalFetch(input, init)
}

const fixture = reactive({ copies: 0, lastCopied: "", lastOpened: "", copyFails: false, blockedMutations: 0, filesCalls: 0 })
Object.assign(window, { uiMobileP1Fixture: fixture })
Object.defineProperty(navigator, "clipboard", {
  configurable: true,
  value: { writeText: async (value: string) => {
    if (fixture.copyFails) throw new Error("Synthetic clipboard rejection")
    fixture.copies += 1
    fixture.lastCopied = value
  } },
})
const catalog = useServiceCatalog()
catalog.services = [
  { id: "github", name: "GitHub", group: "svc", connected: true, mcp_path: "/svc/github/mcp" },
  { id: "skills-manager", name: "Skills Manager from a trusted namespace with a very long label", group: "knowledge", connected: true, mcp_path: "/knowledge/skills-manager/mcp" },
  { id: "disconnected", name: "Unavailable Remote Provider", group: "web", connected: false, mcp_path: "/web/not-connected/mcp" },
  { id: "invalid-path", name: "Untrusted URL", group: "development", connected: true, mcp_path: "//external.invalid/mcp" },
  ...Array.from({ length: 10 }, (_, index) => ({
    id: "fixture-" + index,
    name: index % 2 ? "Provider for very long localized titles " + index : "Instrument " + index,
    group: index % 2 ? "infrastructure" : "observability",
    connected: true,
    mcp_path: "/fixture/" + index + "/mcp",
  })),
]
catalog.checkedAt = "2026-12-07T10:00:00Z"
catalog.showUnavailable = params.get("unavailable") === "1"

const entryNames = [
  "analysis-script-imports-very-very-long-name",
  "архив-с-очень-длинным-названием-и-пробелами",
  "analysis-results",
  "Readme",
  "file-with-long-extension.sample.txt",
  "文件名包含中文字符并且很长",
  ...Array.from({ length: 30 }, (_, index) => "fixture-artifact-name-with-long-prefix-" + index),
]
const entries: FileEntry[] = entryNames.map((name, index) => ({
  name,
  path: (index % 2 === 0 ? name : name + ".txt"),
  type: index % 2 === 0 ? "directory" : "file",
  size_bytes: index % 2 === 0 ? 0 : (index + 1) * 1024,
  modified_at_ns: 0,
}))
controlPanelApi.files = async (path = "", offset = 0, limit = 200): Promise<FilesState> => {
  fixture.lastOpened = path
  fixture.filesCalls += 1
  const page = entries.slice(offset, offset + limit)
  return {
    current_path: path,
    parent_path: "",
    listing: { path, entries: page, count: page.length, total: entries.length, offset, limit, truncated: offset + limit < entries.length },
    stats: { size_bytes: 4096, free_bytes: 1024 * 1024 * 1024 },
    stats_meta: { status: "ready", updated_at: "2026-12-07T10:00:00Z" },
  }
}
controlPanelApi.deleteFile = async () => { fixture.blockedMutations++; throw Error("Fixture forbids deletion") }
controlPanelApi.mkdir = async () => { fixture.blockedMutations++; throw Error("Fixture forbids creation") }
controlPanelApi.uploadFile = async () => { fixture.blockedMutations++; throw Error("Fixture forbids upload") }
controlPanelApi.downloadFile = async () => { fixture.blockedMutations++; throw Error("Fixture forbids download") }

const connections = defineAsyncComponent(() => import("@/features/mcp-services/ServiceCatalog.vue"))
const files = defineAsyncComponent(() => import("@/pages/services/infrastructure/server/ServerFilesPage.vue"))
const view = ref<"connections" | "files">(params.get("view") === "files" ? "files" : "connections")
setLocale(params.get("lang") === "en" ? "en" : "ru")
uiPreferences.theme.value = params.get("theme") === "light" ? "light" : "dark"
uiPreferences.density.value = params.get("density") === "comfortable" ? "comfortable" : "compact"
const toggleView = () => { view.value = view.value === "connections" ? "files" : "connections" }

const app = createApp({
  render: () => h("div", { class: "min-h-screen bg-background text-foreground" }, [
    h("aside", { class: "fixed inset-y-0 left-0 w-12 border-r border-border bg-card", "aria-hidden": "true" }),
    h("main", { class: "ml-12 min-w-0 p-3" }, [
      h("div", { class: "mb-4 flex flex-wrap gap-2 text-xs" }, [
        h("button", { id: "fixture-view", type: "button", class: "rounded border p-2", onClick: toggleView }, view.value === "connections" ? "View files" : "View connections"),
        h("button", { id: "fixture-locale", type: "button", class: "rounded border p-2", onClick: () => setLocale(i18n.global.locale.value === "ru" ? "en" : "ru") }, i18n.global.locale.value === "ru" ? "English" : "Русский"),
        h("button", { id: "fixture-theme", type: "button", class: "rounded border p-2", onClick: () => uiPreferences.theme.value = uiPreferences.theme.value === "dark" ? "light" : "dark" }, uiPreferences.theme.value === "dark" ? "Light" : "Dark"),
        h("button", { id: "fixture-density", type: "button", class: "rounded border p-2", onClick: () => uiPreferences.density.value = uiPreferences.density.value === "compact" ? "comfortable" : "compact" }, uiPreferences.density.value),
        h("button", { id: "fixture-copy-failure", type: "button", class: "rounded border p-2", onClick: () => fixture.copyFails = !fixture.copyFails }, fixture.copyFails ? "Clipboard failure ON" : "Clipboard failure OFF"),
      ]),
      h("output", { id: "fixture-state", class: "mb-2 block break-all text-[10px] text-muted-foreground" }, "copied: " + fixture.copies + " | path: " + fixture.lastOpened + " | blocked: " + fixture.blockedMutations),
      h(view.value === "connections" ? connections : files),
    ]),
  ]),
})
app.use(panelPinia)
app.use(i18n)
app.mount("#app")

/** Browser-measured smoke assertions run only on the synthetic test origin. */
if (params.get("scenario") === "smoke") {
  const report = document.createElement("output")
  report.id = "fixture-assertions"
  report.setAttribute("role", "status")
  report.className = "fixed bottom-0 right-0 z-[2000] max-w-full break-words rounded bg-card p-3 text-xs text-foreground shadow-lg"
  report.textContent = "RUNNING mobile layout checks"
  document.body.append(report)
  const pause = async () => { await nextTick(); await new Promise(resolve => setTimeout(resolve, 120)) }
  const check = (ok: boolean, message: string): void => { if (!ok) throw new Error(message) }
  void (async () => {
    try {
      await pause()
      const connected = catalog.services[0]!
      check(connected.id === "github", "fixture source order changed")
      const label = String(i18n.global.t("services.copyAddress", { name: connected.name }))
      const copies = [...document.querySelectorAll<HTMLButtonElement>("button[aria-label]")]
        .filter(button => button.getAttribute("aria-label") === label && button.getBoundingClientRect().width > 0)
      check(copies.length === 1, "mobile copy action must be visible once")
      const copyButton = copies[0]!
      check(!copyButton.disabled, "connected source copy action must be enabled")
      copyButton.click()
      await pause()
      check(fixture.copies === 1 && fixture.lastCopied.endsWith("/svc/github/mcp"), "copy must use the exact configured GitHub path")
      fixture.copyFails = true
      copyButton.click()
      await pause()
      check(fixture.copies === 1, "failed clipboard operation must not claim copied content")
      const bad = [...document.querySelectorAll<HTMLButtonElement>("button[aria-label]")]
        .find(button => button.getAttribute("aria-label")?.includes("Untrusted URL") && button.getBoundingClientRect().width > 0)
      check(Boolean(bad?.disabled), "unsafe target URL must never offer copy")
      catalog.showUnavailable = true
      await pause()
      const disconnected = [...document.querySelectorAll("li")].find(li => li.textContent?.includes("Unavailable Remote Provider"))
      check(Boolean(disconnected), "disconnected service must be visible on request")
      check([...disconnected!.querySelectorAll<HTMLButtonElement>("button")].every(button => button.disabled), "disconnected service actions must be disabled")
      const switchLabel = String(i18n.global.t("services.showUnavailable"))
      check(Boolean(document.querySelector<HTMLButtonElement>('button[aria-label="' + switchLabel + '"]')), "toggle needs an accessible label")
      view.value = "files"
      await pause()
      const name = "analysis-script-imports-very-very-long-name"
      let fileButton: HTMLButtonElement | undefined
      for (let attempt = 0; attempt < 8; attempt++) {
        fileButton = [...document.querySelectorAll<HTMLButtonElement>("button[title]")]
          .find(button => button.title === name + "/" && button.getBoundingClientRect().width > 0)
        if (fileButton) break
        await pause()
      }
      check(Boolean(fileButton), "long directory must be present in virtualized list")
      const style = getComputedStyle(fileButton!)
      const row = fileButton!.closest<HTMLElement>(".ts-table-row")
      check(style.whiteSpace === "nowrap" && style.textOverflow === "ellipsis" && (style.overflowX === "hidden" || style.overflowX === "clip"), "directory display CSS: whitespace=" + style.whiteSpace + " overflowX=" + style.overflowX + " textOverflow=" + style.textOverflow)
      check(Boolean(row) && fileButton!.getBoundingClientRect().height <= row!.getBoundingClientRect().height, "filename must remain within its virtualized row")
      fileButton!.click()
      await pause()
      check(fixture.lastOpened === name, "directory navigation must preserve exact original path")
      check(fixture.blockedMutations === 0, "test must never perform file mutations")
      check(document.documentElement.classList.contains("dark") === (params.get("theme") !== "light"), "theme preference not applied")
      report.textContent = "PASS: copy, clipboard rejection, URL denial, unavailable state, accessible switch, virtual rows, exact path, no writes"
      report.dataset.result = "pass"
    } catch (error) {
      report.textContent = "FAIL: " + String(error instanceof Error ? error.message : error)
      report.dataset.result = "fail"
    }
  })()
}
