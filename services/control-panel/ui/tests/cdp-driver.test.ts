import { expect, test } from "bun:test"
import { CdpDriver, ensure, until } from "./cdp-driver"

const FIXTURE = "http://127.0.0.1:4187/tests/browser-connection.fixture.html"

// A fresh loopback server and WebSocket per test; nothing contacts Chromium,
// production accounts, Gateway or the user's saved browser profile.
test("CDP socket correctly correlates replies while ignoring asynchronous events", async () => {
  let requestedOrigin: string | null = null
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request, service) {
      const url = new URL(request.url)
      if (url.pathname === "/json/list") {
        return Response.json([{ url: FIXTURE, webSocketDebuggerUrl:
          `ws://127.0.0.1:${service.port}/devtools/page/synthetic` }])
      }
      if (url.pathname === "/devtools/page/synthetic") {
        requestedOrigin = request.headers.get("origin")
        if (service.upgrade(request)) return
      }
      return new Response("Not found", { status: 404 })
    },
    websocket: {
      message(ws, message) {
        const frame = JSON.parse(String(message)) as { id: number, method: string }
        ws.send(JSON.stringify({ method: "Runtime.consoleAPICalled", params: {} }))
        if (frame.method === "Runtime.evaluate") {
          ws.send(JSON.stringify({ id: frame.id, result: { result: { value: 7 } } }))
        } else {
          ws.send(JSON.stringify({ id: frame.id, result: { version: "fixture-version" } }))
        }
      },
    },
  })
  try {
    const driver = await CdpDriver.connect(FIXTURE, server.port)
    try {
      expect(requestedOrigin).toBeNull() // Chromium rejects arbitrary Origin headers.
      expect((await driver.call("Browser.getVersion")).version).toBe("fixture-version")
      expect(await driver.evaluate<number>("3+4")).toBe(7)
      const calls = await Promise.all([
        driver.call("Browser.getVersion"),
        driver.call("Browser.getVersion"),
      ])
      expect(calls.map(call => call.version)).toEqual(["fixture-version", "fixture-version"])
    } finally {
      driver.close()
    }
  } finally {
    server.stop(true)
  }
})

test("CDP rejects redirect to non-loopback debugger even from matching fixture", async () => {
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request) {
      if (new URL(request.url).pathname === "/json/list") {
        return Response.json([{ url: FIXTURE,
          webSocketDebuggerUrl: "ws://untrusted.example/devtools/page/malicious" }])
      }
      return new Response("Not found", { status: 404 })
    },
  })
  try {
    await expect(CdpDriver.connect(FIXTURE, server.port)).rejects.toThrow("untrusted CDP target")
  } finally {
    server.stop(true)
  }
})

test("polling helper handles bounded asynchronous fixture readiness", async () => {
  let count = 0
  const accepted = await until(async () => {
    count++
    return count === 3 ? "ready" : null
  }, "fixture never became ready", 1000)
  expect(accepted).toBe("ready")
  expect(count).toBe(3)
  expect(() => ensure(false, "denied")).toThrow("denied")
})
