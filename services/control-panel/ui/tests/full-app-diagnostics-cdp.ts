/** Full-shell local acceptance. One disposable Chromium page, real App.vue + API + WebSocket. */
import { CdpDriver, ensure, until } from "./cdp-driver"

declare const process: { env: Record<string, string | undefined> }

const port = Number(process.env.BRIAREUS_DIAG_UI_PORT ?? 5191)
const cdpPort = Number(process.env.BRIAREUS_DIAG_CDP_PORT ?? 9327)
const origin = `http://127.0.0.1:${port}`
const url = `${origin}/admin/#calls`
const browser = await CdpDriver.connect(url, cdpPort)
const text = () => browser.evaluate<string>("document.body.innerText")
const has = (needle: string) => text().then(value => value.includes(needle))
const buttons = (label: string) => `button[aria-label=${JSON.stringify(label)}]`
async function action(name: string) {
  const session = await (await fetch(`${origin}/api/identity/session`)).json() as { csrf_token: string }
  const response = await fetch(`${origin}/api/local-ui/diagnostics`, {
    method: "POST", headers: { "X-Briareus-CSRF": session.csrf_token, "Content-Type": "application/json" },
    body: JSON.stringify(name),
  })
  ensure(response.status === 204, `Diagnostic action ${name}: ${response.status}`)
}
async function clickVisible(selector: string) {
  const found = await browser.evaluate<boolean>(`(() => {
    const element = document.querySelector(${JSON.stringify(selector)});
    if (!element) return false;
    element.scrollIntoView({block: "center", inline: "nearest"});
    return true;
  })()`)
  ensure(found, `Missing interactive element: ${selector}`)
  await until(() => browser.onScreen(selector, 1280, 800), `Element is not clickable: ${selector}`)
  await browser.click(selector)
}
async function navigate(hash: string) {
  await browser.evaluate(`location.hash = ${JSON.stringify(hash)}`)
  await until(() => browser.evaluate<boolean>(`location.hash === ${JSON.stringify(hash)}`), `Navigation ${hash} failed`)
}
async function checkShell(width: number) {
  await browser.viewport(width, 800)
  ensure(await browser.geometry(".app-main") !== null, `Missing full app content at ${width}px`)
  ensure(await browser.geometry("#app-navigation") !== null, `Missing full sidebar at ${width}px`)
  ensure(await browser.geometry('[aria-controls="app-navigation"]') !== null, `Missing sidebar trigger at ${width}px`)
  const overflow = await browser.evaluate<number>("document.documentElement.scrollWidth - innerWidth")
  ensure(overflow <= 2, `Full shell horizontal overflow at ${width}px: ${overflow}`)
}
try {
  await action("reset")
  await until(async () => await has("MCP-запросы") && await has("terminal_exec"), "Gateway Calls did not load", 15_000)
  for (const width of [320, 390, 768, 1280]) await checkShell(width)
  await browser.viewport(1280, 800)
  await clickVisible('[aria-controls="app-navigation"]')
  await until(() => browser.evaluate<boolean>('document.querySelector("#app-navigation")?.getAttribute("data-expanded") === "true"'), "Sidebar did not expand")
  await browser.escape()
  await until(() => browser.evaluate<boolean>('document.querySelector("#app-navigation")?.getAttribute("data-expanded") === "false"'), "Sidebar did not close")

  await until(() => browser.geometry(buttons("Подробности MCP-вызова")), "Missing call details")
  await clickVisible(buttons("Подробности MCP-вызова"))
  await until(() => browser.geometry('[data-testid="mcp-call-details"]'), "Call details did not open")
  await until(() => has("arguments"), "MCP request missing")
  await until(() => browser.geometry('[data-testid="call-response"]'), "Missing inline MCP response")
  await clickVisible('[data-testid="call-metadata"] summary')
  await until(() => has("local-operator"), "Missing account")
  await action("complete_latest")
  await until(() => has("isError"), "Live response missing", 15_000)
  await until(async () => await has("Trace ID") && await has("Span ID"), "Missing telemetry after completion")
  await until(() => browser.evaluate<boolean>('document.querySelector("[data-testid=mcp-call-details]")?.textContent?.includes("Успешно") ?? false'), "Open call did not reconcile after completion", 15_000)
  await browser.escape()
  await until(async () => !(await browser.geometry('[data-testid="mcp-call-details"]')), "Details did not close")

  await until(() => browser.geometry('button[aria-label="Подробности MCP-вызова"]'), "Call list missing")
  await clickVisible('[data-testid="call-filters-trigger"]')
  await until(() => browser.geometry('[data-testid="call-filters"]'), "Full-shell filter dialog missing")
  await clickVisible('[data-testid="call-filters"] [role="switch"]')
  await until(() => has("local-operator"), "Verified OIDC logins did not populate the table")
  await clickVisible('[data-testid="apply-call-filters"]')
  await until(async () => !(await browser.geometry('[data-testid="call-filters"]')), "Filters did not close")
  const loaded = () => browser.evaluate<number>('Number(document.querySelector("[data-testid=gateway-calls-panel]")?.getAttribute("data-loaded-count") ?? 0)')
  ensure(await loaded() === 25, "Expected a bounded first page")
  for (let page = 2; page <= 6; page++) {
    await clickVisible('[data-testid="gateway-calls-panel"] button:has(.lucide-chevron-right)')
    await until(async () => await loaded() === (page === 6 ? 7 : 25) && await browser.geometry(`[data-testid="gateway-calls-panel"][data-page="${page}"]`) !== null, "Incorrect Gateway history page")
  }
  ensure(await browser.evaluate<boolean>('document.querySelector("[data-testid=gateway-calls-panel]")?.getAttribute("data-has-more") === "false"'), "Last page still has more rows")

  await navigate("#dashboard")
  await until(() => has("32") || has("132"), "Dashboard lost the Gateway snapshot")
  ensure(await has("132"), "Dashboard total is not the full retained history")
  await navigate("#calls")
  await until(() => has("terminal_exec"), "Calls route lost the Gateway snapshot")
  await action("gateway_unavailable")
  await until(() => browser.evaluate<boolean>('Array.from(document.querySelectorAll("main [role=alert]")).some(e => /Gateway|журнал|journal/i.test(e.textContent ?? ""))'), "Gateway outage not surfaced", 15_000)
  await action("gateway_available")
  await until(() => browser.evaluate<boolean>('!Array.from(document.querySelectorAll("main [role=alert]")).some(e => /Gateway|журнал|journal/i.test(e.textContent ?? ""))'), "Gateway did not recover", 15_000)
  ensure(await has("terminal_exec"), "Gateway history missing after recovery")
  console.log("PASS full App.vue shell: navigation, mobile widths, private detail, live completion, pagination, route cache and Gateway outage")
} finally {
  try { await action("reset") } catch { /* Local rig may have stopped. */ }
  browser.close()
}
