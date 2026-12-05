import { defineStore } from "pinia"
import { panelPinia } from "@/shared/state/pinia"
import { readonly, watch } from "vue"

import { runtimeConfig } from "@/shared/config/runtime"
import { pageActivity } from "@/shared/lib/page-activity"
import { frontendTelemetry } from "@/shared/telemetry/client"
import { authenticatedSocket, invalidateIdentity } from "@/shared/auth/identity"
import { streamEvents } from "./sse"

export type EventTopic = "mcp.calls" | "system.metrics" | "system.notifications" | "browser.runtime" | "management.events" | string
export interface BusEvent<T = unknown> { topic: EventTopic; type: string; occurredAt: string; data: T }
type Handler = (event: BusEvent) => void
type ConnectionStatus = "idle" | "connecting" | "connected" | "reconnecting" | "mock" | "disabled" | "error"

const handlers = new Map<EventTopic, Set<Handler>>()
const useState = defineStore("realtime", { state: () => ({ data: {
  status: "idle" as ConnectionStatus,
  transport: "none" as "none" | "websocket" | "sse" | "mock",
  subscriptions: 0,
  lastEventAt: "",
  lastRemoteEventAt: "",
  enabled: true,
  sessionActive: false,
  active: !pageActivity.state.frozen,
  resumeEpoch: 0,
  retryAttempt: 0,
} }) })
const state = useState(panelPinia).data
let socket: WebSocket | null = null
let socketGeneration = 0
let reconnectTimer = 0
let reconnectAttempt = 0
let connecting: number | null = null
let livenessTimer = 0
const PING_INTERVAL_MS = 15000
const PONG_TIMEOUT_MS = 10000
const CONNECT_TIMEOUT_MS = 10000
const sse = new Map<string, AbortController>()

function dispatch(event: BusEvent, remote = false): void {
  state.lastEventAt = event.occurredAt
  if (remote) state.lastRemoteEventAt = event.occurredAt
  for (const handler of handlers.get(event.topic) ?? []) handler(event)
}

function normalizeRemoteEvent(input: unknown): BusEvent | null {
  if (!input || typeof input !== "object") return null
  const payload = input as Record<string, unknown>
  if (["subscribed", "unsubscribed", "pong", "hello", "ready"].includes(String(payload.type))) return null
  if (typeof payload.topic !== "string" || typeof payload.type !== "string") return null
  const occurredAt = typeof payload.occurredAt === "string"
    ? payload.occurredAt
    : typeof payload.occurred_at === "string"
      ? payload.occurred_at
      : new Date().toISOString()
  return { topic: payload.topic, type: payload.type, occurredAt, data: payload.data }
}

function canConnect(): boolean {
  return state.enabled && state.sessionActive && handlers.size > 0
}

function closeSse(topic: EventTopic): void {
  const source = sse.get(topic)
  if (!source) return
  source.abort()
  sse.delete(topic)
  if (!sse.size && state.transport === "sse") state.transport = "none"
}

function closeAllSse(): void {
  for (const topic of [...sse.keys()]) closeSse(topic)
}

function wireSseCompat(topic: EventTopic): void {
  if (!canConnect() || !state.active || topic !== "mcp.calls" || sse.has(topic) || state.transport === "websocket") return
  const source = new AbortController()
  sse.set(topic, source)
  const opened = () => {
    if (!canConnect() || !state.active || state.transport === "websocket") return closeSse(topic)
    state.status = "connected"
    state.transport = "sse"
    frontendTelemetry.websocket("connected", topic, "sse")
  }
  const received = (data: string) => {
    try {
      dispatch({ topic, type: "item", occurredAt: new Date().toISOString(), data: JSON.parse(data) as unknown }, true)
    } catch (caught) {
      frontendTelemetry.error("realtime.sse_decode", caught, { topic })
    }
  }
  void streamEvents("/api/calls/stream", source.signal, opened, received).catch(() => {
    // EOF and errors both require a fresh connection, unless intentionally closed.
  }).finally(() => {
    if (sse.get(topic) !== source) return
    sse.delete(topic)
    if (source.signal.aborted || !canConnect() || state.transport === "websocket") return
    state.transport = "none"
    state.status = "reconnecting"
    if (!socket && connecting === null && !reconnectTimer) scheduleReconnect()
  })
}

function closeTransports(resetAttempt = true): void {
  clearTimeout(reconnectTimer)
  reconnectTimer = 0
  clearLiveness()
  connecting = null
  closeAllSse()
  const current = socket
  socket = null
  socketGeneration += 1
  current?.close()
  if (resetAttempt) reconnectAttempt = 0
  state.retryAttempt = reconnectAttempt
  state.transport = "none"
}

function clearLiveness(): void {
  clearTimeout(livenessTimer)
  livenessTimer = 0
}

function currentSocket(current: WebSocket, generation: number): boolean {
  return socket === current && generation === socketGeneration
}

function failSocket(current: WebSocket, generation: number, code = 1006): void {
  if (!currentSocket(current, generation)) return
  socket = null
  socketGeneration += 1
  clearLiveness()
  if (state.transport === "websocket") state.transport = "none"
  current.close()
  if (!canConnect()) {
    state.status = state.enabled ? "idle" : "disabled"
    return
  }
  if (code === 4403) {
    state.status = "error"
    frontendTelemetry.websocket("forbidden", undefined, "websocket")
    return
  }
  state.status = "reconnecting"
  if (code === 4401) {
    frontendTelemetry.websocket("authorization_expired", undefined, "websocket")
    const retryGeneration = socketGeneration
    void invalidateIdentity().then(() => {
      if (retryGeneration === socketGeneration && !socket && connecting === null) scheduleReconnect()
    })
    return
  }
  frontendTelemetry.websocket("reconnecting", undefined, "websocket")
  activateCompatFallback()
  scheduleReconnect()
}

function heartbeat(current: WebSocket, generation: number, delay = PING_INTERVAL_MS): void {
  clearLiveness()
  if (!currentSocket(current, generation) || !state.active) return
  livenessTimer = window.setTimeout(() => {
    livenessTimer = 0
    if (!currentSocket(current, generation) || !state.active) return
    if (current.readyState !== WebSocket.OPEN) return failSocket(current, generation)
    try { current.send(JSON.stringify({ type: "ping" })) }
    catch { return failSocket(current, generation) }
    livenessTimer = window.setTimeout(() => failSocket(current, generation), PONG_TIMEOUT_MS)
  }, delay)
}

function sendSubscription(type: "subscribe" | "unsubscribe", topic: EventTopic): void {
  const current = socket
  if (current?.readyState !== WebSocket.OPEN) return
  try { current.send(JSON.stringify({ type, topic })) }
  catch { failSocket(current, socketGeneration) }
}

function activateCompatFallback(): void {
  if (!canConnect() || !state.active || runtimeConfig.events.mode !== "hybrid" || state.transport === "websocket") return
  for (const topic of handlers.keys()) wireSseCompat(topic)
  if (!sse.size) state.status = "reconnecting"
}

function scheduleReconnect(): void {
  if (!canConnect() || !state.active || runtimeConfig.events.mode === "mock") return
  clearTimeout(reconnectTimer)
  const delay = Math.min(30000, 1000 * 2 ** Math.min(reconnectAttempt++, 5))
  state.retryAttempt = reconnectAttempt
  reconnectTimer = window.setTimeout(() => {
    reconnectTimer = 0
    connectWebSocket()
  }, delay)
}

async function connectWebSocket(): Promise<void> {
  if (!canConnect() || !state.active || runtimeConfig.events.mode === "mock" || socket || connecting !== null) return
  const generation = ++socketGeneration
  connecting = generation
  state.status = reconnectAttempt ? "reconnecting" : "connecting"
  const scheme = location.protocol === "https:" ? "wss:" : "ws:"
  const url = runtimeConfig.events.url.startsWith("/")
    ? `${scheme}//${location.host}${runtimeConfig.events.url}`
    : runtimeConfig.events.url
  let current: WebSocket
  try {
    current = await authenticatedSocket(url)
  } catch {
    if (generation === socketGeneration && canConnect()) {
      state.status = "reconnecting"
      activateCompatFallback()
      scheduleReconnect()
    }
    return
  } finally {
    if (connecting === generation) connecting = null
  }
  if (generation !== socketGeneration || !canConnect() || !state.active) {
    current.close()
    if (generation === socketGeneration && canConnect()) state.status = "reconnecting"
    return
  }
  socket = current
  const isCurrent = () => currentSocket(current, generation)
  livenessTimer = window.setTimeout(() => failSocket(current, generation), CONNECT_TIMEOUT_MS)

  current.onopen = () => {
    if (!isCurrent()) return
    if (!canConnect() || !state.active) return failSocket(current, generation)
    closeAllSse()
    state.status = "connected"
    state.transport = "websocket"
    reconnectAttempt = 0
    state.retryAttempt = 0
    frontendTelemetry.websocket("connected", undefined, "websocket")
    for (const topic of handlers.keys()) sendSubscription("subscribe", topic)
    if (isCurrent()) heartbeat(current, generation)
  }
  current.onmessage = (event) => {
    if (!isCurrent()) return
    try {
      const payload: unknown = JSON.parse(event.data)
      if (payload && typeof payload === "object" && "type" in payload && payload.type === "pong") {
        heartbeat(current, generation)
        return
      }
      const normalized = normalizeRemoteEvent(payload)
      if (normalized) dispatch(normalized, true)
    } catch (caught) {
      frontendTelemetry.error("realtime.decode", caught)
    }
  }
  current.onclose = (event) => failSocket(current, generation, event.code)
  current.onerror = () => {
    if (!isCurrent()) return
    frontendTelemetry.websocket("error", undefined, "websocket")
    // CONNECTING/OPEN sockets are bounded even when the browser never emits close.
    // Preserve the actual close code when it arrives.
  }
}

function connectTopics(): void {
  if (!state.enabled) {
    state.status = "disabled"
    return
  }
  if (!state.sessionActive || !handlers.size) {
    state.status = "idle"
    return
  }
  if (runtimeConfig.events.mode === "mock") {
    state.status = "mock"
    state.transport = "mock"
    return
  }
  if (!state.active) {
    state.status = "reconnecting"
    return
  }
  connectWebSocket()
}

function subscribe(topic: EventTopic, handler: Handler): () => void {
  let set = handlers.get(topic)
  const firstForTopic = !set?.size
  if (!set) {
    set = new Set()
    handlers.set(topic, set)
  }
  set.add(handler)
  state.subscriptions = [...handlers.values()].reduce((count, listeners) => count + listeners.size, 0)

  if (firstForTopic && canConnect() && socket?.readyState === WebSocket.OPEN) sendSubscription("subscribe", topic)
  connectTopics()

  return () => {
    const current = handlers.get(topic)
    current?.delete(handler)
    if (!current?.size) {
      handlers.delete(topic)
      closeSse(topic)
      sendSubscription("unsubscribe", topic)
    }
    state.subscriptions = [...handlers.values()].reduce((count, listeners) => count + listeners.size, 0)
    if (!handlers.size) {
      closeTransports()
      state.status = state.enabled ? "idle" : "disabled"
    }
  }
}

function setSessionActive(active: boolean): void {
  if (state.sessionActive === active) {
    if (active) connectTopics()
    return
  }
  state.sessionActive = active
  if (!active) {
    closeTransports()
    state.status = state.enabled ? "idle" : "disabled"
    return
  }
  connectTopics()
}

// The event bus serves every open authenticated tab. Focus/visibility
// are rendering concerns (e.g. Browser Operator), not event admission.
watch(
  () => [pageActivity.state.frozen, pageActivity.state.visible, pageActivity.state.focused] as const,
  ([frozen, visible, focused], [wasFrozen, wasVisible, wasFocused]) => {
    state.active = !frozen
    if (frozen) {
      clearTimeout(reconnectTimer)
      reconnectTimer = 0
      clearLiveness()
      return
    }
    const resumed = wasFrozen || (visible && !wasVisible) || (focused && !wasFocused)
    if (resumed) state.resumeEpoch += 1
    if (!canConnect() || runtimeConfig.events.mode === "mock") return
    if (socket?.readyState === WebSocket.OPEN) {
      if (resumed) heartbeat(socket, socketGeneration, 0)
    } else if (socket?.readyState === WebSocket.CONNECTING) {
      if (resumed) {
        const current = socket
        const generation = socketGeneration
        clearLiveness()
        livenessTimer = window.setTimeout(() => failSocket(current, generation), CONNECT_TIMEOUT_MS)
      }
    } else if (socket) {
      failSocket(socket, socketGeneration)
    } else if (resumed) {
      clearTimeout(reconnectTimer)
      reconnectTimer = 0
      connectWebSocket()
    }
  },
)

function publishMock(topic: EventTopic, type: string, data: unknown): void {
  dispatch({ topic, type, occurredAt: new Date().toISOString(), data })
}

export const eventBus = { state: readonly(state), subscribe, publishMock, setSessionActive }
