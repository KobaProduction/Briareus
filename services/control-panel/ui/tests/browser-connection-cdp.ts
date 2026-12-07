/**
 * Browser Operator HTTPS/HTTP connection popover acceptance against disposable Chromium.
 * Start the synthetic Vite fixture and a new loopback-only browser profile first.
 * No production session or provider credentials are contacted.
 */
import { CdpDriver, delay, ensure, until } from "./cdp-driver"

const FIXTURE = "http://127.0.0.1:4187/tests/browser-connection.fixture.html"
const TRIGGER = "[data-browser-connection-scheme]"
const POPUP = "[data-browser-connection-details]"
// The visible Popper wrapper, never Reka's hidden 1px tooltip accessory.
const TOOLTIP = '[data-reka-popper-content-wrapper]:has([role="tooltip"])'

type Rect = readonly [number, number, number, number]
interface ToolbarItem {
  text: string
  x: number
  y: number
  w: number
  h: number
  right: number
  bottom: number
}
interface ToolbarLayout {
  width: number
  height: number
  left: number
  right: number
  top: number
  bottom: number
  overflow: number
  items: ToolbarItem[]
}

async function triggerIcon(browser: CdpDriver): Promise<string> {
  const icon = await browser.evaluate<unknown>(
    `document.querySelector(${JSON.stringify(TRIGGER)})?.querySelector('svg')?.outerHTML`,
  )
  ensure(typeof icon === "string", "Missing browser connection icon")
  return icon
}

async function httpsIcon(browser: CdpDriver): Promise<string> {
  const icon = await triggerIcon(browser)
  ensure(icon.includes("lucide-lock-keyhole-icon"), "HTTPS toolbar changed the lock icon")
  return icon
}

async function tooltipVisible(browser: CdpDriver): Promise<boolean> {
  const rect = await browser.geometry(TOOLTIP)
  return Boolean(rect && rect.w > 10 && rect.h > 10 && rect.x >= -1
    && rect.y >= -1 && rect.visibility === "visible")
}

async function geometry(browser: CdpDriver): Promise<Rect[]> {
  const positions = await Promise.all([
    browser.requireGeometry(TRIGGER),
    browser.requireGeometry(".browser-screen"),
  ])
  return positions.map(rect => [rect.x, rect.y, rect.w, rect.h] as const)
}

async function popupText(browser: CdpDriver): Promise<string> {
  const rect = await browser.geometry(POPUP)
  return rect?.text ?? ""
}

async function schemeIs(browser: CdpDriver, expected: string): Promise<boolean> {
  return await browser.evaluate<string | undefined>(
    `document.querySelector(${JSON.stringify(TRIGGER)})?.dataset.scheme`,
  ) === expected
}

function assertStableGeometry(before: Rect[], after: Rect[], label: string): void {
  ensure(before.length === after.length, `Layout element count changed in ${label}`)
  for (let i = 0; i < before.length; i++) {
    const prior = before[i]!
    const current = after[i]!
    for (let n = 0; n < prior.length; n++) {
      ensure(Math.abs(prior[n]! - current[n]!) <= 0.5, `${label} changed browser layout`)
    }
  }
}

async function checkHttps(browser: CdpDriver, width: number, height: number): Promise<void> {
  await browser.viewport(width, height)
  await until(() => schemeIs(browser, "https"), "HTTPS state not received")
  await delay(200)
  const previous = await geometry(browser)
  const icon = await httpsIcon(browser)
  await browser.mouse("mouseMoved", width - 5, height - 5)
  await browser.hover(TRIGGER)
  await until(() => tooltipVisible(browser), "HTTPS hover tooltip not visible")
  ensure((await browser.requireGeometry(TOOLTIP)).text.includes("HTTPS connection"), "Wrong hover tooltip")
  const count = await browser.evaluate<number>("connectionFixture.securityRequests")
  await browser.click(TRIGGER)
  await until(() => browser.onScreen(POPUP, width, height), "Popover not visible after click")
  ensure((await popupText(browser)).includes("Reading Chromium"), "Certificate loading state missing")
  ensure(await triggerIcon(browser) === icon, "HTTPS lock changed during loading")
  await until(async () => (await popupText(browser)).includes("Fixture CA"), "Certificate not visible")
  const content = await popupText(browser)
  for (const required of ["fixture.example", "TLS 1.3", "Valid until", "secure connection"]) {
    ensure(content.includes(required), `Missing certificate detail: ${required}`)
  }
  ensure(await browser.onScreen(POPUP, width, height), "Certificate panel off-screen")
  ensure(await triggerIcon(browser) === icon, "HTTPS lock changed after certificate arrival")
  ensure(await browser.evaluate<number>("connectionFixture.securityRequests") === count + 1,
    "Certificate request count mismatch")
  const refreshes = await browser.evaluate<number>("connectionFixture.refreshes")
  await until(async () => (await browser.evaluate<number>("connectionFixture.refreshes")) >= refreshes + 2,
    "Missing periodic refresh")
  ensure(await browser.onScreen(POPUP, width, height), "Popover disappeared on refresh")
  assertStableGeometry(previous, await geometry(browser), "certificate refresh")
  await browser.escape()
  await until(async () => (await browser.geometry(POPUP)) === null, "Escape did not close popover")
  ensure(await browser.evaluate<boolean>(
    `document.activeElement === document.querySelector(${JSON.stringify(TRIGGER)})`,
  ), "Escape did not restore trigger focus")
  await browser.click(TRIGGER)
  await until(() => browser.onScreen(POPUP, width, height), "Repeated click did not reopen")
  await browser.click(TRIGGER)
  await until(async () => (await browser.geometry(POPUP)) === null, "Trigger did not close popover")
  ensure(await browser.evaluate<number>("connectionFixture.navigationRequests") === 0,
    "Popover unexpectedly triggered navigation")
  ensure(await triggerIcon(browser) === icon, "HTTPS lock changed after dismissal")
  console.log(`PASS ${width}x${height}: hover, click, certificate, refresh, geometry, Escape/toggle`)
}

async function checkUnavailableAndHttp(browser: CdpDriver): Promise<void> {
  const icon = await httpsIcon(browser)
  await browser.evaluate("connectionFixture.fail=true")
  await browser.click(TRIGGER)
  await until(async () => (await popupText(browser)).includes("Certificate details are unavailable"),
    "Missing unavailable certificate state")
  ensure(await browser.onScreen(POPUP, 390, 640), "Unavailable certificate popup off-screen")
  await browser.escape()
  await until(async () => (await browser.geometry(POPUP)) === null, "Missing close after unavailable state")
  ensure(await triggerIcon(browser) === icon, "Certificate unavailable changed lock")
  await browser.evaluate("connectionFixture.fail=false;connectionFixture.insecure=true")
  await browser.click(TRIGGER)
  await until(async () => (await popupText(browser)).includes("ERR_CERT_DATE_INVALID"),
    "Missing certificate warning")
  ensure((await popupText(browser)).includes("security warning"), "Warning not surfaced")
  ensure(await triggerIcon(browser) === icon, "Certificate error changed HTTPS scheme icon")
  await browser.escape()
  await until(async () => (await browser.geometry(POPUP)) === null, "Missing close after security warning")
  await browser.evaluate('connectionFixture.insecure=false;connectionFixture.url="http://fixture.example/page"')
  await until(() => schemeIs(browser, "http"), "HTTP scheme not received")
  ensure((await triggerIcon(browser)).includes("lucide-lock-keyhole-open-icon"), "HTTP lock icon not open")
  const requests = await browser.evaluate<number>("connectionFixture.securityRequests")
  await browser.click(TRIGGER)
  await until(() => browser.onScreen(POPUP, 390, 640), "HTTP popup not visible")
  const content = await popupText(browser)
  ensure(content.includes("HTTP") && !content.includes("Fixture CA"), "HTTP popup exposed HTTPS certificate")
  ensure(await browser.evaluate<number>("connectionFixture.securityRequests") === requests,
    "HTTP popup requested HTTPS certificate")
  await browser.clickAt(380, 620)
  await until(async () => (await browser.geometry(POPUP)) === null, "Outside click did not close")
  console.log("PASS stable HTTPS lock, certificate warning/unavailable, HTTP and outside dismissal")
}

async function checkSettings(browser: CdpDriver, width: number, height: number): Promise<void> {
  const previous = await geometry(browser)
  ensure(await browser.evaluate<number>('document.querySelectorAll("[data-browser-settings]").length') === 1,
    "Settings should appear once")
  ensure(await browser.evaluate<number>('document.querySelectorAll("[data-browser-display-controls]").length') === 0,
    "Duplicated browser display controls")
  await browser.click("[data-browser-settings]")
  const dialog = '[role="dialog"]:has([data-browser-display-scale])'
  await until(() => browser.onScreen(dialog, width, height), "Unified settings not visible")
  for (const selector of ["[data-browser-viewport-actual]", "[data-browser-display-scale]"]) {
    ensure(await browser.evaluate<number>(
      `document.querySelectorAll(${JSON.stringify(selector)}).length`,
    ) === 1, `Missing settings field ${selector}`)
  }
  const g = await browser.requireGeometry(dialog)
  ensure(g.text.includes("Stop Chromium"), "Runtime controls absent in unified settings")
  ensure(await browser.evaluate<boolean>('document.querySelector("[data-browser-display-scale]").disabled') === false,
    "Scale control disabled")
  ensure((await browser.evaluate<string>(
    'document.querySelector("[data-browser-viewport-actual]").textContent',
  )).includes("1280"), "Actual remote viewport missing")
  await browser.click(`${dialog} button[aria-label="Close"]`)
  await until(async () => (await browser.geometry(dialog)) === null, "Settings did not close")
  assertStableGeometry(previous, await geometry(browser), "settings")
  console.log(`PASS ${width}x${height}: one settings entry, viewport, scale and runtime controls`)
}

async function checkToolbar(browser: CdpDriver): Promise<void> {
  await until(() => browser.evaluate<boolean>(
    "typeof window.connectionFixture?.setLocale === 'function'",
  ), "Fixture locale control not ready")
  await until(() => schemeIs(browser, "https"), "Operator not ready")
  const locales: [string, string[]][] = [
    ["en", ["Agents", "Agent developer mode", "Restart", "Settings"]],
    ["ru", ["Агенты", "Developer для агентов", "Перезапуск", "Настройки"]],
  ]
  for (const [locale, labels] of locales) {
    await browser.evaluate(`connectionFixture.setLocale(${JSON.stringify(locale)})`)
    await until(async () => (await browser.evaluate<string>(
      'document.querySelector("[data-browser-settings]").textContent.trim()',
    )) === labels[3], "Toolbar locale not applied")
    for (const width of [1024, 640, 520, 390, 320, 240]) {
      await browser.viewport(Math.max(width, 320), 768)
      await browser.evaluate(`document.querySelector("#app").style.width="${width}px"`)
      await delay(100)
      const layout = await browser.evaluate<ToolbarLayout>(`(() => {
        const bar = document.querySelector('.browser-access-toolbar');
        const box = bar.getBoundingClientRect();
        const items = ['[data-browser-toolbar-access]', '[data-browser-toolbar-developer]',
          '[data-browser-restart]', '[data-browser-settings]'].map(selector => {
          const el = document.querySelector(selector), r = el.getBoundingClientRect();
          return { text: el.textContent.trim().replace(/\\s+/g,' '), x:r.x,
            y:r.y, w:r.width, h:r.height, right:r.right, bottom:r.bottom };
        });
        return { width:box.width, height:box.height, left:box.left,
          right:box.right, top:box.top, bottom:box.bottom,
          overflow:bar.scrollWidth-bar.clientWidth, items };
      })()`)
      ensure(JSON.stringify(layout.items.map(item => item.text)) === JSON.stringify(labels),
        `Toolbar labels do not match ${locale}/${width}: ${JSON.stringify(layout)}`)
      ensure(layout.overflow <= 1, `Toolbar scroll overflow at ${locale}/${width}: ${JSON.stringify(layout)}`)
      for (const item of layout.items) {
        ensure(item.x >= layout.left - 1 && item.right <= layout.right + 1,
          `Toolbar item outside horizontal bounds ${locale}/${width}: ${JSON.stringify(layout)}`)
        ensure(item.y >= layout.top - 1 && item.bottom <= layout.bottom + 1,
          `Toolbar item outside vertical bounds ${locale}/${width}: ${JSON.stringify(layout)}`)
        ensure(item.h >= 27, `Toolbar touch target too short ${locale}/${width}`)
      }
      const rows = new Set(layout.items.map(item => Math.round(item.y)))
      if (width >= 520) ensure(rows.size === 1, `Toolbar unexpectedly wrapped at ${width}px`)
      for (const [i, left] of layout.items.entries()) {
        for (const right of layout.items.slice(i + 1)) {
          const overlapX = Math.min(left.right, right.right) - Math.max(left.x, right.x)
          const overlapY = Math.min(left.bottom, right.bottom) - Math.max(left.y, right.y)
          ensure(overlapX <= 0.5 || overlapY <= 0.5,
            `Toolbar controls overlap at ${locale}/${width}: ${JSON.stringify(layout)}`)
        }
      }
      console.log(`PASS ${locale} toolbar width=${width}: ${rows.size} row(s), height=${layout.height}`)
    }
  }
  await browser.evaluate('document.querySelector("#app").style.width=""; connectionFixture.setLocale("en")')
}

async function main(): Promise<void> {
  const browser = await CdpDriver.connect(FIXTURE, 9222)
  try {
    await checkToolbar(browser)
    for (const [width, height] of [[1024, 768], [390, 640]]) {
      await checkHttps(browser, width!, height!)
      await checkSettings(browser, width!, height!)
    }
    await checkUnavailableAndHttp(browser)
    console.log("ALL CONNECTION CHECKS PASSED")
  } catch (error) {
    console.error(JSON.stringify({
      trigger: await browser.geometry(TRIGGER),
      popup: await browser.geometry(POPUP),
      tooltip: await browser.geometry(TOOLTIP),
      fixture: await browser.evaluate("connectionFixture"),
    }))
    throw error
  } finally {
    browser.close()
  }
}

await main()
