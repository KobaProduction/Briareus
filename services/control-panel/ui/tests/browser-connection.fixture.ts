/** Isolated browser-only regression fixture. Never shipped in the UI image. */
import { createApp, h, defineAsyncComponent } from "vue"
import { TooltipProvider } from "reka-ui"
import { panelPinia } from "@/shared/state/pinia"
import "@/app/styles.css"

if (!["127.0.0.1", "server-mcp-hand"].includes(location.hostname)) throw new Error("Isolated loopback fixture only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const fixture = { url: "https://fixture.example/page", securityRequests: 0, refreshes: 0, navigationRequests: 0, fail: false, insecure: false, viewport: { width:1280, height:720 }, viewportRevision: 0, viewportWrites: 0 }
Object.assign(window, { connectionFixture: fixture })
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.pathname === "/api/identity/session" && url.origin === location.origin) return Response.json({ authenticated: true, subject: "fixture-only", display_name: "Fixture", expires_at: Math.floor(Date.now()/1000) + 3600, csrf_token: "f".repeat(43) })
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return originalFetch(input, init)
  if (url.pathname === "/api/browser/viewport" && init?.method === "PUT") {
    const body = JSON.parse(String(init.body)) as {page_id:string;width:number;height:number}
    if (body.page_id !== "fixture-page") throw new Error("Wrong fixture page")
    fixture.viewport = {width:body.width,height:body.height}
    fixture.viewportRevision++
    fixture.viewportWrites++
    for (const socket of sockets) socket.state()
    return Response.json({page_id:body.page_id,viewport:fixture.viewport,viewport_revision:fixture.viewportRevision})
  }
  throw new Error("Unexpected fixture HTTP request")
}
const sockets = new Set<FixtureSocket>()
class FixtureSocket {
  static OPEN = 1; static CONNECTING = 0; static CLOSED = 3
  readyState = 0
  onopen: (() => void) | null = null
  onmessage: ((event: {data:string}) => void) | null = null
  onclose: ((event: {code:number}) => void) | null = null
  onerror: (() => void) | null = null
  constructor(url: URL | string) {
    if (!String(url).endsWith("/api/browser/operator/ws")) throw new Error("Unexpected fixture socket")
    sockets.add(this)
    setTimeout(() => { this.readyState=1; this.onopen?.(); this.state() }, 0)
  }
  message(value: unknown) { if (this.readyState === 1) this.onmessage?.({data:JSON.stringify(value)}) }
  state(requestId?: string) {
    this.message({type:"state", request_id:requestId, selected_page_id:"fixture-page", pages:[{page_id:"fixture-page", title:"Fixture page", url:fixture.url}], capabilities:{connection_info:true,correlated_refresh:true,correlated_selection:true,set_viewport:true}, tab_policy:{max_tabs:20,idle_close_enabled:true,idle_timeout_seconds:300}, viewport:fixture.viewport, viewport_revision:fixture.viewportRevision, stream_id:"fixture-stream", running:true})
  }
  send(raw:string) {
    const cmd=JSON.parse(raw)
    if (cmd.type === "refresh_state") { fixture.refreshes++; setTimeout(()=>this.state(cmd.request_id), 20) }
    else if (cmd.type === "connection_info") {
      fixture.securityRequests++
      if (cmd.page_id !== "fixture-page" || cmd.url !== fixture.url) throw new Error("Wrong document")
      setTimeout(()=>this.message({type:"connection_info", page_id:cmd.page_id, request_id:cmd.request_id, info:fixture.fail ? null : {state:fixture.insecure ? "insecure-broken" : "secure",certificate:{subject:"fixture.example",issuer:"Fixture CA",protocol:"TLS 1.3",cipher:"AES_128_GCM",valid_from:1700000000,valid_to:1800000000,...(fixture.insecure ? {network_error:"net::ERR_CERT_DATE_INVALID"} : {})}}}), 650)
    } else if (cmd.type === "navigate") { fixture.navigationRequests++ }
  }
  close() {sockets.delete(this);this.readyState=3;this.onclose?.({code:1000})}
}
Object.defineProperty(window, "WebSocket", {value: FixtureSocket, configurable:true})
const operator = defineAsyncComponent(()=>import("@/pages/services/web/playwright/BrowserOperator.vue"))
const app=createApp({render:()=>h(TooltipProvider,{delayDuration:150,skipDelayDuration:100,ignoreNonKeyboardFocus:true},{default:()=>h(operator)})})
app.use(panelPinia)
const {i18n}=await import("@/shared/i18n")
i18n.global.locale.value="en"
Object.assign(fixture, { setLocale: (locale: "en" | "ru") => { i18n.global.locale.value = locale } })
app.use(i18n)
app.mount("#app")
