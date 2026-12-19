import { CdpDriver, ensure, until } from "./cdp-driver"

const origin = "http://127.0.0.1:5193"
const fixtureUrl = origin + "/admin/#settings/workspace-capacity"
const panel = 'section[aria-labelledby="workspace-capacity-title"]'
const input = "#workspace-capacity-count"
const save = panel + ' button[type="submit"]'
const path = "/api/workspace-capacity"

interface Session { authenticated?: boolean; csrf_token?: unknown }
interface Counters { desired_count: number; active_count: number; available_count: number }

class EmptyWorkspaceFixture {
  constructor(private readonly csrf: string) {}

  static async connect(): Promise<EmptyWorkspaceFixture> {
    const response = await fetch(origin + "/api/identity/session", {
      redirect: "error", signal: AbortSignal.timeout(5000),
    })
    ensure(response.ok, "Isolated fixture session is unavailable")
    const session = await response.json() as Session
    ensure(session.authenticated && typeof session.csrf_token === "string", "Fixture session is invalid")
    return new EmptyWorkspaceFixture(session.csrf_token)
  }

  private send(method: string, urlPath: string, body?: object, key?: string): Promise<Response> {
    const headers = new Headers({ "X-Briareus-CSRF": this.csrf })
    if (body !== undefined) headers.set("Content-Type", "application/json")
    if (key !== undefined) headers.set("Idempotency-Key", key)
    return fetch(origin + urlPath, {
      method, headers, body: body === undefined ? undefined : JSON.stringify(body),
      redirect: "error", signal: AbortSignal.timeout(5000),
    })
  }

  async counts(): Promise<Counters> {
    const response = await this.send("GET", path)
    ensure(response.ok, "Workspace fixture counts request failed")
    return await response.json() as Counters
  }

  async reserve(id: string): Promise<number> {
    const response = await this.send("POST", path + "/leases", {}, id)
    return response.status
  }

  async release(id: string): Promise<void> {
    const response = await this.send("DELETE", path + "/leases/" + id)
    ensure(response.ok, "Empty test reservation could not be released")
  }

  async resize(desired: number, expected: number): Promise<number> {
    const response = await this.send("PUT", path, { desired_count: desired, expected_desired_count: expected })
    return response.status
  }
}

async function visibleCounts(driver: CdpDriver): Promise<number[] | null> {
  const selector = JSON.stringify(panel + " dl dd")
  return await driver.evaluate<number[] | null>("(() => { const values = Array.from(document.querySelectorAll(" +
    selector + ")); return values.length === 3 ? values.map(e => Number(e.textContent)) : null; })()")
}

async function assertCounters(driver: CdpDriver, expected: number[]): Promise<void> {
  await until(async () => {
    const value = await visibleCounts(driver)
    return value !== null && value.every((count, i) => count === expected[i])
  }, "Editor counters did not match the isolated API state: " + expected.join("/"))
}

async function typeLimit(driver: CdpDriver, value: string): Promise<void> {
  await driver.click(input)
  const selected = await driver.evaluate<boolean>("(() => { const field = document.querySelector(" +
    JSON.stringify(input) + "); if (!(field instanceof HTMLInputElement)) return false;" +
    " field.select(); return document.activeElement === field; })()")
  ensure(selected, "Slot limit input is not editable")
  await driver.call("Input.insertText", { text: value })
}

async function assertScope(driver: CdpDriver): Promise<void> {
  const title = await driver.requireGeometry("#workspace-capacity-title")
  ensure(/Места для тестовых рабочих областей|Test workspace slots/.test(title.text), "Missing test-only title")
  const text = await driver.evaluate<string>("document.querySelector(" + JSON.stringify(panel) + ").innerText")
  ensure(/Не меняет число воркеров Ghidra и лимиты анализа|does not change Ghidra workers or analysis capacity/i.test(text),
    "Missing visible distinction from native Ghidra capacity")
}

async function refreshFixture(driver: CdpDriver): Promise<CdpDriver> {
  const started = await driver.evaluate<number>(
    "(() => { setTimeout(() => location.reload(), 25); return performance.timeOrigin; })()",
  )
  driver.close()
  const next = await CdpDriver.connect(fixtureUrl, 9328)
  try {
    await until(async () => {
      try {
        return await next.evaluate<boolean>("location.href === " + JSON.stringify(fixtureUrl) +
          " && performance.timeOrigin > " + started + " && document.readyState === 'complete'")
      } catch (error) {
        if (!/Cannot find (?:default execution )?context|Cannot find context|Not attached to an active page/i.test(String(error))) throw error
        return false
      }
    }, "Fixture reload did not create a new document")
    return next
  } catch (error) {
    next.close()
    throw error
  }
}

async function growInBrowser(driver: CdpDriver, fixture: EmptyWorkspaceFixture): Promise<void> {
  await assertCounters(driver, [2, 0, 2])
  await typeLimit(driver, "10")
  await until(() => driver.evaluate<boolean>("document.querySelector(" + JSON.stringify(save) + ")?.disabled === false"),
    "Save did not enable for 10")
  await driver.click(save)
  await assertCounters(driver, [10, 0, 10])
  ensure((await fixture.counts()).desired_count === 10, "Browser save did not persist in the fixture API")
}

async function assertFullPool(driver: CdpDriver, fixture: EmptyWorkspaceFixture, keys: string[]): Promise<void> {
  ensure(await fixture.reserve(keys[0]) === 200, "Replay should preserve the existing empty reservation")
  ensure(await fixture.reserve(crypto.randomUUID()) === 409, "Eleventh empty reservation did not fail closed")
  ensure(await fixture.resize(9, 10) === 409, "Reduction evicted an occupied empty reservation")
  await assertCounters(driver, [10, 10, 0])
  await typeLimit(driver, "9")
  ensure(await driver.evaluate<boolean>("document.querySelector(" + JSON.stringify(save) + ")?.disabled === true"),
    "Browser permitted reduction below the occupied reservation count")
}

async function reserveEmptyFixture(fixture: EmptyWorkspaceFixture, keys: string[]): Promise<void> {
  for (let i = 0; i < 10; i += 1) {
    const id = crypto.randomUUID()
    ensure(await fixture.reserve(id) === 201, "Could not reserve an empty test workspace")
    keys.push(id)
  }
}

async function narrowViewport(driver: CdpDriver): Promise<void> {
  await driver.viewport(390, 844)
  const scrolled = await driver.evaluate<boolean>("(() => { const field = document.querySelector(" +
    JSON.stringify(input) + "); if (!field) return false; field.scrollIntoView({block:'center'}); return true; })()")
  ensure(scrolled, "Workspace slot field missing at narrow viewport")
  await until(() => driver.onScreen(input, 390, 844), "Workspace slot field not reachable at narrow viewport")
}

const fixture = await EmptyWorkspaceFixture.connect()
let driver = await CdpDriver.connect(fixtureUrl, 9328)
const reserved: string[] = []
let stage = "verify the isolated editor"
try {
  ensure(await driver.evaluate<boolean>('location.hash === "#settings/workspace-capacity"'), "Fixture did not open the Workspace settings route")
  await assertScope(driver)
  stage = "save the new limit"
  await driver.viewport(1365, 900)
  await growInBrowser(driver, fixture)

  stage = "reload and read the saved limit"
  driver = await refreshFixture(driver)
  await assertCounters(driver, [10, 0, 10])

  stage = "fill and reload the empty workspace pool"
  await reserveEmptyFixture(fixture, reserved)
  driver = await refreshFixture(driver)
  await assertFullPool(driver, fixture, reserved)

  stage = "release the reservations and read the reset limit"
  for (const id of reserved) await fixture.release(id)
  reserved.length = 0
  ensure(await fixture.resize(2, 10) === 200, "Could not reset the empty test fixture")
  driver = await refreshFixture(driver)
  await assertCounters(driver, [2, 0, 2])

  stage = "verify the narrow viewport"
  await narrowViewport(driver)
  console.log("Workspace editor Chromium fixture: save/refresh, 10 empty slots, no eviction, release/reset and narrow viewport passed.")
} catch (error) {
  throw new Error("Workspace fixture could not " + stage + ": " + String(error), { cause: error })
} finally {
  for (const id of reserved) await fixture.release(id).catch(() => undefined)
  driver.close()
}
