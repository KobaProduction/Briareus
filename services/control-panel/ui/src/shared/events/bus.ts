import { defineStore } from "pinia"
import { panelPinia } from "@/shared/state/pinia"
import { readonly, watch } from "vue"

import { runtimeConfig } from "@/shared/config/runtime"
import { pageActivity } from "@/shared/lib/page-activity"
import { frontendTelemetry } from "@/shared/telemetry/client"
import { authenticatedSocket, invalidateIdentity } from "@/shared/auth/identity"
import { streamEvents } from "./sse"

export type EventTopic = "mcp.calls" | "gateway.calls" | "system.metrics" | "system.notifications" | "browser.runtime" | "management.events" | string
export interface BusEvent<T = unknown> { topic: EventTopic; type: string; occurredAt: string; data: T }
type Handler = (event: BusEvent) => void
type ConnectionStatus = "idle" | "connecting" | "connected" | "reconnecting" | "mock" | "disabled" | "error"

const handlers = new Map<EventTopic, Set<Handler>>()
const useState = defineStore("realtime", { state: () => ({ data: {
  status: "idle" as ConnectionStatus,
  transport: "none" as "none" | "websocket" | "sse" | "mock",
  subscriptions: 0,
  readyTopics: [] as EventTopic[],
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
let authorizationBlocked = false
let livenessTimer = 0
const PING_INTERVAL_MS = 15000
const PONG_TIMEOUT_MS = 10000
const CONNECT_TIMEOUT_MS = 10000
const sse = new Map<string, AbortController>()

function dispatch(event: BusEvent, remote = false): void {
  state.lastEventAt = event.occurredAt
  if (remote) state.lastRemoteEventAt = event.occurredAt
  for (const handler of [...(handlers.get(event.topic) ?? [])]) {
    try { handler(event) }
    catch (caught) { frontendTelemetry.error("realtime.handler", caught, { topic: event.topic }) }
  }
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
      : ""
  if (!occurredAt || !Number.isFinite(Date.parse(occurredAt))) return null
  return { topic: payload.topic, type: payload.type, occurredAt, data: payload.data }
}

function canConnect(): boolean {
  return state.enabled && state.sessionActive && !authorizationBlocked && handlers.size > 0
}

function topicReady(topic: EventTopic): boolean {
  return state.sessionActive && state.enabled && state.active
    && (state.transport === "mock" || state.readyTopics.includes(topic))
}

function setTopicReady(topic: EventTopic, ready: boolean): void {
  state.readyTopics = ready
    ? [...new Set([...state.readyTopics, topic])]
    : state.readyTopics.filter(value => value !== topic)
}

function closeSse(topic: EventTopic): void {
  const source = sse.get(topic)
  if (!source) return
  source.abort()
  sse.delete(topic)
  if (state.transport === "sse") {
    setTopicReady(topic, false)
    if (!sse.size) state.transport = "none"
  }
}

function closeAllSse(): void {
  for (const topic of [...sse.keys()]) closeSse(topic)
}

function wireSseCompat(topic: EventTopic): void {
  if (!canConnect() || !state.active || topic !== "mcp.calls" || sse.has(topic) || state.transport === "websocket") return
  const source = new AbortController()
  sse.set(topic, source)
  const opened = () => {
    if (sse.get(topic) !== source || source.signal.aborted) return
    if (!canConnect() || !state.active || state.transport === "websocket") return closeSse(topic)
    state.status = "connected"
    state.transport = "sse"
    setTopicReady(topic, true)
    frontendTelemetry.websocket("connected", topic, "sse")
  }
  const received = (data: string) => {
    if (sse.get(topic) !== source || source.signal.aborted || !topicReady(topic)) return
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
    setTopicReady(topic, false)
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
  state.readyTopics = []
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
  if (state.transport === "websocket") {
    state.transport = "none"
    state.readyTopics = []
  }
  current.close()
  if (!canConnect()) {
    state.status = state.enabled ? "idle" : "disabled"
    return
  }
  if (code === 4403) {
    authorizationBlocked = true
    closeAllSse()
    state.readyTopics = []
    state.status = "error"
    frontendTelemetry.websocket("forbidden", undefined, "websocket")
    return
  }
  state.status = "reconnecting"
  if (code === 4401) {
    closeAllSse()
    state.readyTopics = []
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
  if (current?.readyState !== WebSocket.OPEN || state.transport !== "websocket" || state.status !== "connected") return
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
    state.transport = "websocket"
    state.readyTopics = []
    state.status = "connecting"
    // The existing connect deadline also covers the protocol ready message.
  }
  current.onmessage = (event) => {
    if (!isCurrent()) return
    try {
      const payload: unknown = JSON.parse(event.data)
      if (payload && typeof payload === "object" && "type" in payload) {
        if (payload.type === "ready" && state.status === "connecting") {
          state.status = "connected"
          reconnectAttempt = 0
          state.retryAttempt = 0
          frontendTelemetry.websocket("connected", undefined, "websocket")
          for (const topic of handlers.keys()) sendSubscription("subscribe", topic)
          if (isCurrent()) heartbeat(current, generation)
          return
        }
        if (payload.type === "pong" && state.status === "connected") {
          heartbeat(current, generation)
          return
        }
        if (payload.type === "subscribed" || payload.type === "unsubscribed") {
          if ("topics" in payload && Array.isArray(payload.topics)) {
            state.readyTopics = payload.topics.filter(
              (topic): topic is string => typeof topic === "string" && handlers.has(topic),
            )
          }
          return
        }
      }
      const normalized = normalizeRemoteEvent(payload)
      if (normalized && topicReady(normalized.topic)) dispatch(normalized, true)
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
  if (authorizationBlocked) { state.status = "error"; return }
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
  if (state.transport === "sse") activateCompatFallback()
  connectTopics()

  return () => {
    const current = handlers.get(topic)
    current?.delete(handler)
    if (!current?.size) {
      handlers.delete(topic)
      setTopicReady(topic, false)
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
    authorizationBlocked = false
    closeTransports()
    state.lastEventAt = ""
    state.lastRemoteEventAt = ""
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
      if (resumed) {
        if (state.status === "connecting") {
          const current = socket
          const generation = socketGeneration
          clearLiveness()
          livenessTimer = window.setTimeout(() => failSocket(current, generation), CONNECT_TIMEOUT_MS)
        } else heartbeat(socket, socketGeneration, 0)
      }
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

export const eventBus = { state: readonly(state), subscribe, publishMock, setSessionActive, topicReady,
  allTopicsReady: () => state.subscriptions > 0 && [...handlers.keys()].every(topicReady),
}
