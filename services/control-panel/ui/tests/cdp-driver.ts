/**
 * Isolated Chromium DevTools Protocol client for Briareus UI acceptance.
 * Refuses non-loopback CDP targets and accepts exactly one fixture URL.
 * This test-only module is never imported by the production UI.
 */
export type CdpParams = Record<string, unknown>
export type CdpObject = Record<string, unknown>

export interface Geometry {
  x: number
  y: number
  w: number
  h: number
  visibility: string
  display: string
  hit: boolean
  text: string
}

export function ensure(condition: unknown, detail: string): asserts condition {
  if (!condition) throw new Error(detail)
}

export async function delay(ms: number): Promise<void> {
  await new Promise<void>(resolve => setTimeout(resolve, ms))
}

export async function until<T>(
  check: () => T | Promise<T>,
  detail: string,
  timeoutMs = 8000,
): Promise<NonNullable<T>> {
  const deadline = performance.now() + timeoutMs
  while (performance.now() < deadline) {
    const result = await check()
    if (result) return result as NonNullable<T>
    await delay(60)
  }
  throw new Error(detail)
}

interface Target {
  url: string
  webSocketDebuggerUrl?: string
}
interface CdpReply {
  id?: number
  result?: CdpObject
  error?: CdpObject
}

export class CdpDriver {
  private sequence = 0
  private pending = new Map<number, {
    resolve: (value: CdpObject) => void
    reject: (error: Error) => void
  }>()
  private closed = false

  private constructor(private readonly socket: WebSocket) {
    socket.addEventListener("message", event => {
      let frame: CdpReply
      try {
        if (typeof event.data !== "string") throw new Error("non-text CDP frame")
        frame = JSON.parse(event.data) as CdpReply
      } catch (error) {
        this.failPending(new Error(`Invalid CDP reply: ${String(error)}`))
        return
      }
      if (typeof frame.id !== "number") return // Unsolicited CDP event.
      const entry = this.pending.get(frame.id)
      if (!entry) return // Other/stale request; cannot complete the current call.
      this.pending.delete(frame.id)
      if (frame.error) entry.reject(new Error(`CDP error: ${JSON.stringify(frame.error)}`))
      else if (frame.result && typeof frame.result === "object") entry.resolve(frame.result)
      else entry.reject(new Error("CDP reply missing result"))
    })
    socket.addEventListener("close", () => {
      this.closed = true
      this.failPending(new Error("CDP transport closed"))
    })
    socket.addEventListener("error", () => {
      this.failPending(new Error("CDP transport failed"))
    })
  }

  static async connect(expectedFixtureUrl: string, port: number): Promise<CdpDriver> {
    const fixture = new URL(expectedFixtureUrl)
    ensure(fixture.protocol === "http:" && fixture.hostname === "127.0.0.1", "Only a loopback fixture is allowed")
    ensure(Number.isInteger(port) && port > 1024 && port <= 65535, "Invalid loopback CDP port")
    const wsUrl = await until(async () => {
      try {
        const response = await fetch(`http://127.0.0.1:${port}/json/list`, {
          signal: AbortSignal.timeout(1000),
          redirect: "error",
        })
        if (!response.ok) return null
        const targets = await response.json() as Target[]
        return targets.find(page => page.url === expectedFixtureUrl)?.webSocketDebuggerUrl ?? null
      } catch {
        return null
      }
    }, `Isolated Chromium fixture not found at ${expectedFixtureUrl}`)
    const endpoint = new URL(wsUrl)
    ensure(
      endpoint.protocol === "ws:"
        && endpoint.hostname === "127.0.0.1"
        && endpoint.port === String(port)
        && endpoint.pathname.startsWith("/devtools/page/"),
      "Chrome returned an untrusted CDP target",
    )
    const socket = new WebSocket(endpoint.toString())
    await new Promise<void>((resolve, reject) => {
      const expiry = setTimeout(() => reject(new Error("CDP socket did not open")), 5000)
      socket.addEventListener("open", () => { clearTimeout(expiry); resolve() }, { once: true })
      socket.addEventListener("error", () => { clearTimeout(expiry); reject(new Error("CDP socket rejected")) }, { once: true })
    })
    return new CdpDriver(socket)
  }

  private failPending(error: Error): void {
    for (const entry of this.pending.values()) entry.reject(error)
    this.pending.clear()
  }

  async call(method: string, params: CdpParams = {}): Promise<CdpObject> {
    ensure(!this.closed && this.socket.readyState === WebSocket.OPEN, "CDP socket is unavailable")
    const id = ++this.sequence
    return await new Promise<CdpObject>((resolve, reject) => {
      const deadline = setTimeout(() => {
        const entry = this.pending.get(id)
        if (entry) {
          this.pending.delete(id)
          entry.reject(new Error(`Timed out waiting for ${method}`))
        }
      }, 5000)
      this.pending.set(id, {
        resolve: value => { clearTimeout(deadline); resolve(value) },
        reject: error => { clearTimeout(deadline); reject(error) },
      })
      try {
        this.socket.send(JSON.stringify({ id, method, params }))
      } catch (error) {
        this.pending.delete(id)
        clearTimeout(deadline)
        reject(error instanceof Error ? error : new Error(String(error)))
      }
    })
  }

  async evaluate<T = unknown>(expression: string): Promise<T> {
    const result = await this.call("Runtime.evaluate", { expression, returnByValue: true })
    ensure(!result.exceptionDetails, "Browser fixture JavaScript evaluation failed")
    const remote = result.result as CdpObject | undefined
    ensure(remote && "value" in remote, `No primitive/serializable value for ${expression}`)
    return remote.value as T
  }

  async geometry(selector: string): Promise<Geometry | null> {
    return await this.evaluate<Geometry | null>(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      const r = el.getBoundingClientRect(), s = getComputedStyle(el);
      return { x:r.x,y:r.y,w:r.width,h:r.height,visibility:s.visibility,
        display:s.display,hit:!!document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)
          ?.closest(${JSON.stringify(selector)}),text:el.innerText };
    })()`)
  }

  async requireGeometry(selector: string): Promise<Geometry> {
    return await until(() => this.geometry(selector), `Missing visible element: ${selector}`)
  }

  async onScreen(selector: string, width: number, height: number): Promise<boolean> {
    const g = await this.geometry(selector)
    return Boolean(g && g.w > 0 && g.h > 0 && g.visibility === "visible"
      && g.display !== "none" && g.hit && g.x >= -1 && g.y >= -1
      && g.x + g.w <= width + 1 && g.y + g.h <= height + 1)
  }

  async mouse(type: string, x: number, y: number, params: CdpParams = {}): Promise<void> {
    await this.call("Input.dispatchMouseEvent", { type, x, y, ...params })
  }

  async hover(selector: string): Promise<void> {
    const g = await this.requireGeometry(selector)
    await this.mouse("mouseMoved", g.x + g.w / 2, g.y + g.h / 2)
  }

  async clickAt(x: number, y: number): Promise<void> {
    await this.mouse("mouseMoved", x, y)
    await this.mouse("mousePressed", x, y, { button: "left", buttons: 1, clickCount: 1 })
    await this.mouse("mouseReleased", x, y, { button: "left", buttons: 0, clickCount: 1 })
  }

  async click(selector: string): Promise<void> {
    const g = await this.requireGeometry(selector)
    await this.clickAt(g.x + g.w / 2, g.y + g.h / 2)
  }

  async escape(): Promise<void> {
    for (const type of ["keyDown", "keyUp"]) {
      await this.call("Input.dispatchKeyEvent", {
        type, key: "Escape", code: "Escape", windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27,
      })
    }
  }

  async viewport(width: number, height: number): Promise<void> {
    await this.call("Emulation.setDeviceMetricsOverride", {
      width, height, deviceScaleFactor: 1, mobile: false,
    })
  }

  close(): void {
    this.closed = true
    this.socket.close()
    this.failPending(new Error("CDP client closed"))
  }
}
