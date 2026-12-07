/** #598 isolated browser fixture. Synthetic data only, no production requests. */
import { createApp, h, nextTick, ref } from "vue"
import { ConfigProvider } from "ant-design-vue"
import { TooltipProvider } from "reka-ui"
import { panelPinia } from "@/shared/state/pinia"
import { setLocale, i18n } from "@/shared/i18n"
import { callStore } from "@/pages/calls/model/call-store"
import CallsPage from "@/pages/calls/CallsPage.vue"
import ToastHost from "@/shared/notifications/ToastHost.vue"
import { notifications } from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
import "ant-design-vue/dist/reset.css"
import "@/app/styles.css"

const validHosts = new Set(["127.0.0.1", "localhost", "server-mcp-hand"])
if (!validHosts.has(location.hostname)) throw new Error("Not an isolated private-network test origin")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, events: { mode: "mock" }, telemetry: { enabled: false } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const request = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (request.origin !== location.origin || request.pathname.startsWith("/api/")) {
    throw new Error("Non-fixture HTTP request forbidden")
  }
  return originalFetch(input, init)
}
// Avoid unauthenticated API calls while retaining real CallsPage/Ant controls.
callStore.ensure = async () => {}
const params = new URLSearchParams(location.search)
setLocale(params.get("lang") === "en" ? "en" : "ru")
const measurement = ref("not measured")
const show = (level: "info" | "error") => {
  notifications.push({
    title: level === "error" ? "Synthetic failure" : "Synthetic update",
    description: "Local fixture only, no production action",
    level, timeoutMs: 0,
  })
}
function measure() {
  const comboboxes = [...document.querySelectorAll<HTMLElement>('[role="combobox"]')].map(e => ({
    name: e.getAttribute("aria-label") ?? e.getAttribute("aria-labelledby") ?? "",
    id: e.id,
    labels: [...((e as HTMLInputElement).labels ?? [])].map(label => label.textContent?.trim().slice(0, 60)),
    parentAria: e.closest(".ant-select")?.getAttribute("aria-label"),
    role: e.getAttribute("role"),
  }))
  const alerts = [...document.querySelectorAll<HTMLElement>('[role="status"],[role="alert"]')].map(e => ({
    role: e.getAttribute("role"), live: e.getAttribute("aria-live"), text: e.textContent?.trim().slice(0, 60),
  }))
  const dismiss = [...document.querySelectorAll<HTMLButtonElement>('button[aria-label*="Synthetic"]')].map(e => e.getAttribute("aria-label"))
  measurement.value = JSON.stringify({ comboboxes, alerts, dismiss })
}
const app = createApp({render: () => h(ConfigProvider, null, { default: () => h(TooltipProvider, null, {
  default: () => h("main", { class: "min-h-screen bg-background p-4 text-foreground" }, [
    h("h1", {class: "text-base font-semibold mb-3"}, "Control Panel a11y — synthetic"),
    h("nav", {class:"my-2 flex gap-2 flex-wrap"}, [
      h(Button, {id:"notify-info", onClick: () => show("info")}, ()=>"Info toast"),
      h(Button, {id:"notify-error", variant:"destructive", onClick: () => show("error")}, ()=>"Error toast"),
      h(Button, {id:"measure", variant:"outline", onClick:measure}, ()=>"Measure"),
    ]),
    h("output", {id:"audit-output",class:"block break-all text-xs mb-3"},measurement.value),
    h(CallsPage),
    h(ToastHost),
  ])
}) })})
app.use(panelPinia)
app.use(i18n)
app.mount("#app")

/** Browser-measured smoke assertions for real CallsPage/ToastHost. */
if (params.get("scenario") === "smoke") {
  const report = document.createElement("output")
  report.id = "audit-smoke-result"
  report.setAttribute("role", "status")
  report.className = "fixed bottom-0 right-0 z-[3000] max-w-full break-words bg-card p-3 text-xs"
  report.textContent = "RUNNING accessibility fixture"
  document.body.append(report)
  const check = (condition: boolean, message: string): void => { if (!condition) throw new Error(message) }
  void (async () => {
    try {
      await nextTick()
      await new Promise(resolve => setTimeout(resolve, 120))
      const names = [
        "calls.viewMode", "calls.module", "calls.tool",
        "common.provider", "calls.account", "common.status",
      ].map(key => String(i18n.global.t(key)))
      const inputs = [...document.querySelectorAll<HTMLInputElement>('input[role="combobox"]')]
      check(inputs.length === 6, "Expected six actual Ant Select inputs, got " + inputs.length)
      for (let index = 0; index < names.length; index++) {
        const input = inputs[index]!
        const text = [...(input.labels ?? [])].map(label => label.textContent?.trim() || "")
        check(text.includes(names[index]!), "Missing associated label for combobox " + names[index])
      }
      const closeName = String(i18n.global.t("common.close"))
      for (const level of ["info", "error"] as const) {
        const title = "Synthetic " + level
        const toastId = notifications.push({ level, title, description: "Fixture only", timeoutMs: 0 })
        await nextTick()
        const role = level === "error" ? "alert" : "status"
        const live = level === "error" ? "assertive" : "polite"
        const alert = [...document.querySelectorAll<HTMLElement>("article[role]")].find(node => node.textContent?.includes(title))
        check(alert?.getAttribute("role") === role && alert?.getAttribute("aria-live") === live, "Invalid " + level + " announcement")
        check(alert?.getAttribute("aria-atomic") === "true", "Toast announcement must be atomic")
        const dismiss = alert?.querySelector<HTMLButtonElement>("button[aria-label]")
        check(dismiss?.getAttribute("aria-label") === closeName + ": " + title, "Toast dismiss button must identify its message")
        dismiss.click()
        await nextTick()
        check(!notifications.items.value.some(item => item.id === toastId), "Dismiss must remove the exact notification")
      }
      report.textContent = "PASS: six labelled Ant comboboxes; polite info and assertive error; named dismiss in " + i18n.global.locale.value
      report.dataset.result = "pass"
    } catch (error) {
      report.textContent = "FAIL: " + String(error instanceof Error ? error.message : error)
      report.dataset.result = "fail"
    }
  })()
}
