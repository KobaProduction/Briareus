import { createApp, defineAsyncComponent } from "vue"
import { panelPinia } from "@/shared/state/pinia"
import "@/app/styles.css"

async function bootstrap(): Promise<void> {
  const app = createApp(defineAsyncComponent(() => import("@/app/App.vue")))
  app.use(panelPinia)
  app.config.errorHandler = (error) => {
    if (import.meta.env.DEV) showDevBootstrapError(error)
  }
  // Install persistence before importing modules that instantiate shared stores.
  const [{ i18n }, { frontendTelemetry }, { notifications }] = await Promise.all([
    import("@/shared/i18n"), import("@/shared/telemetry/client"), import("@/shared/notifications/bus"),
  ])
  app.use(i18n)
  window.addEventListener("error", event => { frontendTelemetry.error("window.error", event.error ?? event.message); notifications.error(String(i18n.global.t("panelMessages.frontendError"))) })
  window.addEventListener("unhandledrejection", event => { frontendTelemetry.error("unhandledrejection", event.reason); notifications.error(String(i18n.global.t("panelMessages.unhandledFrontendError"))) })
  frontendTelemetry.event("app.start", { language: navigator.language, user_agent_family: navigator.userAgent.includes("Chrome") ? "chromium" : "other" })
  app.mount("#app")
}

function showDevBootstrapError(error: unknown): void {
  const root = document.getElementById("app")
  if (!root || !import.meta.env.DEV) return
  const message = error instanceof Error ? error.message : "Unknown frontend initialization error"
  const node = document.createElement("pre")
  node.setAttribute("role", "alert")
  node.style.cssText = "white-space:pre-wrap;padding:24px;color:#dc2626;font:14px monospace"
  node.textContent = `Local UI error: ${message}`
  root.replaceChildren(node)
}

void bootstrap().catch(showDevBootstrapError)
