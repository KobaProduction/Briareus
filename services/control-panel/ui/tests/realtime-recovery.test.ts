import { expect, test } from "bun:test"
import { nextTick } from "vue"
// Load the i18n environment detector before installing the temporary browser globals.
import "vue-i18n"
import { MemoryStorage } from "./browser-storage"

test("unfocused open tab receives realtime and recovers silent socket failure", async () => {
  const saved = new Map<string, PropertyDescriptor | undefined>()
  const put = (key: string, value: unknown) => {
    saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key))
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value })
  }
  let now = 0
  let nextTimer = 1
  const timers = new Map<number, { at: number; callback: () => void }>()
  const setTimer = (callback: () => void, delay = 0) => {
    const id = nextTimer++
    timers.set(id, { at: now + delay, callback })
    return id
  }
  const clearTimer = (id: number) => timers.delete(id)
  async function flush() { for (let i = 0; i < 30; i++) await Promise.resolve(); await nextTick() }
  async function advance(ms: number) {
    const end = now + ms
    for (;;) {
      const first = [...timers.entries()].sort((a, b) => a[1].at - b[1].at)[0]
      if (!first || first[1].at > end) break
      now = first[1].at
      timers.delete(first[0])
      first[1].callback()
      await flush()
    }
    now = end
    await flush()
  }
  class FixtureSocket {
    static readonly OPEN = 1
    static readonly CONNECTING = 0
    readyState = 0
    sent: string[] = []
    onopen: (() => void) | null = null
    onclose: ((event: { code: number }) => void) | null = null
    onmessage: ((event: { data: string }) => void) | null = null
    onerror: (() => void) | null = null
    constructor(_url: unknown, _protocols: unknown) { sockets.push(this) }
    send(data: string) { this.sent.push(data) }
    open() { this.readyState = 1; this.onopen?.() }
    message(value: unknown) { this.onmessage?.({ data: JSON.stringify(value) }) }
    close() { this.readyState = 3; this.onclose?.({ code: 1006 }) }
  }
  const sockets: FixtureSocket[] = []
  const location = new URL("https://panel.fixture.test/admin/")
  const fixtureWindow = Object.assign(new EventTarget(), {
    location, localStorage: new MemoryStorage(),
    matchMedia: () => ({ matches: false }),
    setTimeout: setTimer, clearTimeout: clearTimer, setInterval: () => 0,
    __BRIAREUS_CONTROL_PANEL_UI_CONFIG__: {
      telemetry: { enabled: false }, events: { mode: "websocket", url: "/api/realtime" },
    },
  })
  const fixtureDocument = Object.assign(new EventTarget(), {
    visibilityState: "visible", hasFocus: () => false, createElement: () => ({}),
    documentElement: { classList: { toggle: () => undefined }, dataset: {} },
  })
  put("window", fixtureWindow)
  put("document", fixtureDocument)
  put("location", location)
  put("WebSocket", FixtureSocket)
  put("setTimeout", setTimer)
  put("clearTimeout", clearTimer)
  let sessionStatus = 200
  put("fetch", async () => Response.json({
    authenticated: true, subject: "realtime-fixture",
    csrf_token: "r".repeat(43), display_name: "Fixture",
    locale: "en", expires_at: Math.floor(Date.now() / 1000) + 3600,
  }, { status: sessionStatus }))
  let stop: (() => void) | undefined
  let deactivate: (() => void) | undefined
  try {
    const identity = await import("../src/shared/auth/identity")
    await identity.refreshIdentity()
    const { eventBus } = await import("../src/shared/events/bus")
    const received: string[] = []
    stop = eventBus.subscribe("mcp.calls", event => received.push(event.type))
    deactivate = () => eventBus.setSessionActive(false)
    eventBus.setSessionActive(true)
    await flush()
    expect(sockets).toHaveLength(1)
    sockets[0].open()
    expect(eventBus.topicReady("mcp.calls")).toBe(false)
    sockets[0].message({ type: "ready" })
    expect(eventBus.topicReady("mcp.calls")).toBe(false)
    sockets[0].message({ type: "subscribed", topics: ["mcp.calls"] })
    expect(eventBus.topicReady("mcp.calls")).toBe(true)
    sockets[0].message({ topic: "mcp.calls", type: "snapshot", occurred_at: "2026-01-01T00:00:00Z", data: { events: [] } })
    expect(received).toEqual(["snapshot"])
    expect(eventBus.state.status).toBe("connected")
    fixtureDocument.visibilityState = "hidden"
    fixtureDocument.dispatchEvent(new Event("visibilitychange"))
    await flush()
    sockets[0].message({ topic: "mcp.calls", type: "batch", occurred_at: "2026-01-01T00:00:00Z", data: { events: [] } })
    expect(received).toEqual(["snapshot", "batch"])
    expect(eventBus.state.status).toBe("connected")
    await advance(15000)
    expect(sockets[0].sent.some(value => JSON.parse(value).type === "ping")).toBe(true)
    sockets[0].message({ type: "pong" })
    await advance(15000)
    // Keep an OPEN socket that no longer receives messages.
    await advance(10000)
    expect(sockets[0].readyState).toBe(3)
    expect(eventBus.state.status).not.toBe("connected")
    await advance(2000)
    expect(sockets).toHaveLength(2)
    sockets[1].open()
    sockets[1].message({ type: "ready" })
    sockets[1].message({ type: "subscribed", topics: ["mcp.calls"] })
    sockets[1].message({ topic: "mcp.calls", type: "snapshot", occurred_at: "2026-01-01T00:00:00Z", data: { events: [] } })
    expect(received).toEqual(["snapshot", "batch", "snapshot"])
    expect(eventBus.state.status).toBe("connected")
    fixtureDocument.dispatchEvent(new Event("freeze"))
    await flush()
    expect(eventBus.state.active).toBe(false)
    expect(timers.size).toBe(0)
    fixtureDocument.visibilityState = "visible"
    fixtureDocument.dispatchEvent(new Event("resume"))
    await flush()
    expect(eventBus.state.active).toBe(true)
    expect(eventBus.state.resumeEpoch).toBe(1)
    await advance(0)
    expect(sockets[1].sent.some(value => JSON.parse(value).type === "ping")).toBe(true)
    const { callStore } = await import("../src/pages/calls/model/call-store")
    const { callsApi } = await import("../src/shared/api/calls")
    const originalCalls = callsApi.calls
    const record = (id: string) => ({
      id, request_id: id, module: "fixture", tool: "tool", account_id: "", provider: "",
      status: "success" as const, duration_ms: 1, error_type: "", arguments_json: "{}",
      result_json: "{}", error_message: "", occurred_at: "2026-01-01T00:00:00Z",
    })
    let records = [record("first")]
    const response = () => ({ events: records.slice(), count: records.length, total: records.length,
      limit: 100, offset: 0, has_more: true, next_cursor: "older" })
    let finishOlder: (() => void) | undefined
    let deferOlder = true
    callsApi.calls = async query => {
      if (typeof query === "object" && query.cursor && deferOlder) {
        const old = response()
        return new Promise(resolve => { finishOlder = () => resolve(old) })
      }
      return response()
    }
    try {
      callStore.start()
      callStore.setSessionActive(true)
      await flush()
      const older = callStore.loadMore()
      expect(callStore.state.loadingMore).toBe(true)
      await callStore.refresh()
      expect(callStore.state.loadingMore).toBe(false)
      finishOlder?.()
      await older
      expect(callStore.state.loadingMore).toBe(false)
      deferOlder = false
      await callStore.loadMore()
      expect(callStore.state.loadingMore).toBe(false)
      callStore.setFollowingLive(false)
      const second = record("second")
      records = [second, ...records]
      const delta = { topic: "mcp.calls", type: "batch", occurred_at: second.occurred_at, data: { events: [second] } }
      sockets[1].message(delta)
      sockets[1].message(delta)
      expect(callStore.state.pending.map(item => item.id)).toEqual(["second"])
      expect(callStore.state.total).toBe(2)
      callStore.applyPending()
      expect(callStore.state.rows).toHaveLength(2)
      records = [second]
      sockets[1].message({ ...delta, type: "calls.deleted", data: { id: "first" } })
      await advance(25)
      expect(callStore.state.rows.map(item => item.id)).toEqual(["second"])
      expect(callStore.state.total).toBe(1)
      records = []
      sockets[1].message({ ...delta, type: "calls.cleared", data: { deleted: 1 } })
      await advance(25)
      expect(callStore.state.rows).toHaveLength(0)
      expect(callStore.state.total).toBe(0)
    } finally {
      callStore.setSessionActive(false)
      callStore.stop()
      callsApi.calls = originalCalls
    }
    deactivate()
    stop()
    expect(timers.size).toBe(0)
    sessionStatus = 401
    await identity.refreshIdentity()
  } finally {
    deactivate?.()
    stop?.()
    for (const [key, descriptor] of saved) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor)
      else Reflect.deleteProperty(globalThis, key)
    }
  }
})
