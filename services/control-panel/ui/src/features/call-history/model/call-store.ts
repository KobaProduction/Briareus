import { defineStore } from "pinia"
import { panelPinia } from "@/shared/state/pinia"
import { readonly, watch, type WatchStopHandle } from "vue"

import { callsApi, isInvocationRecord, type InvocationQuery, type InvocationRecord } from "@/shared/api/calls"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { CALL_CHUNK_SIZE, enqueueCalls, mergeCallJournal } from "./call-journal"

export type CallViewMode = "infinite" | "pagination"
export interface CallFilters {
  module: string
  tool: string
  provider: string
  account_id: string
  status: "" | "success" | "error"
  search: string
}

const RECENT_CACHE_SIZE = 100
const emptyFilters = (): CallFilters => ({ module: "", tool: "", provider: "", account_id: "", status: "", search: "" })

const useState = defineStore("mcp-calls", { state: () => ({ data: {
  recent: [] as InvocationRecord[],
  recentHydrated: false,
  recentLoading: false,
  recentError: "",
  rows: [] as InvocationRecord[],
  pending: [] as InvocationRecord[],
  loading: false,
  loadingMore: false,
  error: "",
  hydrated: false,
  synced: false,
  followingLive: true,
  nextCursor: "",
  hasMore: false,
  total: 0,
  mode: "infinite" as CallViewMode,
  filters: emptyFilters(),
  pageRows: [] as InvocationRecord[],
  page: 1,
  pageSize: 50,
  pageTotal: 0,
  pageLoading: false,
  pageHydrated: false,
  relativeTime: true,
} }) })
const state = useState(panelPinia).data

let started = false
let sessionActive = false
let unsubscribe: undefined | (() => void)
let stopStatus: WatchStopHandle | undefined
let requestRun = 0
let recentRun = 0
let pageRun = 0
let eventEpoch = 0
let recentReady = false
let rowsReady = false
let pageReady = false
let reconcileTimer = 0

function liveTransport(): boolean {
  return sessionActive && eventBus.topicReady("mcp.calls") && eventBus.state.transport !== "sse"
}

function setSynced(value: boolean): void {
  const explorerReady = state.mode === "pagination" ? pageReady : rowsReady
  state.synced = value && liveTransport() && recentReady && explorerReady
}

function queryFilters(extra: InvocationQuery = {}): InvocationQuery {
  return {
    ...extra,
    ...(state.filters.module ? { module: state.filters.module } : {}),
    ...(state.filters.tool ? { tool: state.filters.tool } : {}),
    ...(state.filters.provider ? { provider: state.filters.provider } : {}),
    ...(state.filters.account_id ? { account_id: state.filters.account_id } : {}),
    ...(state.filters.status ? { status: state.filters.status } : {}),
    ...(state.filters.search ? { search: state.filters.search } : {}),
  }
}

function matchesFilters(item: InvocationRecord): boolean {
  if (state.filters.module && item.module !== state.filters.module) return false
  if (state.filters.tool && item.tool !== state.filters.tool) return false
  if (state.filters.provider && item.provider !== state.filters.provider) return false
  if (state.filters.account_id && item.account_id !== state.filters.account_id) return false
  if (state.filters.status && item.status !== state.filters.status) return false
  const search = state.filters.search.trim().toLocaleLowerCase()
  if (!search) return true
  return [item.module, item.tool, item.request_id, item.provider, item.account_id]
    .some(value => value.toLocaleLowerCase().includes(search))
}

function acceptIncoming(items: InvocationRecord[]): void {
  if (!items.length) return
  const recentKnown = new Set(state.recent.map(item => item.id))
  state.recent = mergeCallJournal(state.recent, items, RECENT_CACHE_SIZE)

  const relevant = items.filter(matchesFilters)
  if (!relevant.length) return
  const known = new Set([...recentKnown, ...[...state.rows, ...state.pending, ...state.pageRows].map(item => item.id)])
  const unseen = new Set(relevant.filter(item => !known.has(item.id)).map(item => item.id)).size
  if (state.followingLive) state.rows = mergeCallJournal(state.rows, relevant)
  else state.pending = enqueueCalls(state.pending, relevant, state.rows)
  if (rowsReady) state.total += unseen

  if (state.page === 1) {
    const pageUnseen = unseen
    state.pageRows = mergeCallJournal(state.pageRows, relevant, state.pageSize)
    if (pageReady) state.pageTotal += pageUnseen
  } else if (pageReady && unseen) {
    // Inserts change offset pagination. Keep the viewed page stable but offer
    // authoritative refresh rather than claiming its old offset is current.
    pageReady = false
    setSynced(false)
  }
}

function scheduleReconcile(delay = 25): void {
  window.clearTimeout(reconcileTimer)
  reconcileTimer = window.setTimeout(() => {
    reconcileTimer = 0
    void reconcile(false).catch(() => undefined)
    if (state.mode === "pagination") void loadPage(state.page, false).catch(() => undefined)
  }, delay)
}

function handle(event: BusEvent): void {
  if (!sessionActive) return
  eventEpoch += 1
  if (event.type === "calls.deleted") {
    const data = event.data as { id?: unknown } | null
    if (typeof data?.id === "string") remove(data.id)
    return
  }
  if (event.type === "retention_applied" || event.type === "calls.cleared") {
    clearAndRefresh()
    return
  }
  if (event.type === "snapshot") {
    const payload = event.data as { events?: InvocationRecord[] } | null
    if (Array.isArray(payload?.events)) {
      recentRun += 1
      state.recent = mergeCallJournal([], payload.events.filter(isInvocationRecord), RECENT_CACHE_SIZE)
      state.recentHydrated = true
      state.recentLoading = false
      state.recentError = ""
      recentReady = true
    }
    rowsReady = pageReady = false
    setSynced(false)
    scheduleReconcile(0)
    return
  }
  if (event.type === "batch") {
    const payload = event.data as { events?: InvocationRecord[] } | null
    acceptIncoming(Array.isArray(payload?.events) ? payload.events.filter(isInvocationRecord) : [])
  } else if (event.type === "item" && isInvocationRecord(event.data)) {
    acceptIncoming([event.data])
  }
}

async function reconcileRecent(): Promise<void> {
  const run = ++recentRun
  const startedAtEpoch = eventEpoch
  recentReady = false
  setSynced(false)
  state.recentLoading = true
  state.recentError = ""
  try {
    const page = await callsApi.calls({ limit: RECENT_CACHE_SIZE }, { notifyErrors: false })
    if (run !== recentRun) return
    state.recent = startedAtEpoch === eventEpoch
      ? mergeCallJournal([], page.events, RECENT_CACHE_SIZE)
      : mergeCallJournal(page.events, state.recent, RECENT_CACHE_SIZE)
    state.recentHydrated = true
    recentReady = true
    setSynced(true)
  } catch (caught) {
    if (run === recentRun) {
      state.recentError = caught instanceof Error ? caught.message : "Unable to load recent calls"
      setSynced(false)
    }
  } finally {
    if (run === recentRun) state.recentLoading = false
  }
}

async function reconcile(notifyErrors = false): Promise<void> {
  const run = ++requestRun
  const startedAtEpoch = eventEpoch
  rowsReady = false
  setSynced(false)
  state.loadingMore = false
  state.loading = true
  state.error = ""
  try {
    const calls = await callsApi.calls(queryFilters({ limit: CALL_CHUNK_SIZE }), { notifyErrors })
    if (run !== requestRun) return
    if (startedAtEpoch !== eventEpoch) {
      scheduleReconcile(0)
      return
    }
    state.rows = mergeCallJournal([], calls.events)
    state.pending = []
    state.nextCursor = calls.next_cursor
    state.hasMore = calls.has_more
    state.total = calls.total
    state.hydrated = true
    rowsReady = true
    setSynced(true)
  } catch (caught) {
    if (run !== requestRun) return
    state.error = caught instanceof Error ? caught.message : "Unable to load calls"
    setSynced(false)
    throw caught
  } finally {
    if (run === requestRun) state.loading = false
  }
}

async function loadMore(): Promise<void> {
  if (state.loading || state.loadingMore || !state.hasMore || !state.nextCursor) return
  const run = requestRun
  state.loadingMore = true
  try {
    const page = await callsApi.calls(queryFilters({ limit: CALL_CHUNK_SIZE, cursor: state.nextCursor }), { notifyErrors: false })
    if (run !== requestRun) return
    state.rows = mergeCallJournal(state.rows, page.events)
    state.nextCursor = page.next_cursor
    state.hasMore = page.has_more
    state.total = page.total
  } catch (caught) {
    if (run === requestRun) state.error = caught instanceof Error ? caught.message : "Unable to load older calls"
  } finally {
    if (run === requestRun) state.loadingMore = false
  }
}

async function loadPage(page = state.page, notifyErrors = false): Promise<void> {
  const normalizedPage = Math.max(1, page)
  const run = ++pageRun
  const startedAtEpoch = eventEpoch
  pageReady = false
  setSynced(false)
  state.pageLoading = true
  state.error = ""
  try {
    const result = await callsApi.calls(queryFilters({
      limit: state.pageSize,
      offset: (normalizedPage - 1) * state.pageSize,
    }), { notifyErrors })
    if (run !== pageRun) return
    state.page = normalizedPage
    if (normalizedPage === 1 && startedAtEpoch !== eventEpoch) {
      state.pageRows = mergeCallJournal(result.events, state.pageRows, state.pageSize)
      state.pageTotal = Math.max(result.total, state.pageTotal)
    } else {
      state.pageRows = result.events
      state.pageTotal = result.total
    }
    state.pageHydrated = true
    pageReady = true
    setSynced(true)
  } catch (caught) {
    if (run === pageRun) {
      state.error = caught instanceof Error ? caught.message : "Unable to load calls page"
      state.pageHydrated = false
      setSynced(false)
    }
    throw caught
  } finally {
    if (run === pageRun) state.pageLoading = false
  }
}

async function setMode(mode: CallViewMode): Promise<void> {
  if (state.mode === mode) return
  state.mode = mode
  if (mode === "pagination") {
    state.pageHydrated = false
    setSynced(false)
    await loadPage(1, false)
  }
  else if (!rowsReady) await reconcile(false)
  else setSynced(true)
}

async function setFilters(filters: Partial<CallFilters>): Promise<void> {
  requestRun += 1
  pageRun += 1
  state.loading = false
  state.loadingMore = false
  state.pageLoading = false
  rowsReady = pageReady = false
  state.filters = { ...state.filters, ...filters }
  state.rows = []
  state.pending = []
  state.hydrated = false
  state.nextCursor = ""
  state.hasMore = false
  state.total = 0
  state.page = 1
  state.pageRows = []
  state.pageTotal = 0
  state.pageHydrated = false
  setSynced(false)
  if (state.mode === "pagination") await loadPage(1, false)
  else await reconcile(false)
}

async function setPage(page: number): Promise<void> { await loadPage(page, true) }
async function setPageSize(pageSize: number): Promise<void> {
  state.pageSize = Math.max(1, pageSize)
  await loadPage(1, true)
}

function setRelativeTime(enabled: boolean): void { state.relativeTime = enabled }
function setFollowingLive(value: boolean): void { state.followingLive = value }
function applyPending(): void {
  state.rows = mergeCallJournal(state.rows, state.pending)
  state.pending = []
  state.followingLive = true
}
function leaveView(): void { applyPending() }

function remove(id: string): void {
  requestRun += 1
  recentRun += 1
  pageRun += 1
  state.loading = state.loadingMore = state.pageLoading = state.recentLoading = false
  const existed = [...state.rows, ...state.pending].some(item => item.id === id)
  const existedPage = state.pageRows.some(item => item.id === id)
  state.recent = state.recent.filter(item => item.id !== id)
  state.rows = state.rows.filter(item => item.id !== id)
  state.pending = state.pending.filter(item => item.id !== id)
  state.pageRows = state.pageRows.filter(item => item.id !== id)
  if (existed) state.total = Math.max(0, state.total - 1)
  if (existedPage) state.pageTotal = Math.max(0, state.pageTotal - 1)
  recentReady = rowsReady = pageReady = false
  setSynced(false)
  if (sessionActive) {
    void reconcileRecent()
    scheduleReconcile(0)
  }
}

function clear(): void {
  requestRun += 1
  recentRun += 1
  pageRun += 1
  recentReady = rowsReady = pageReady = false
  state.loading = state.loadingMore = state.pageLoading = state.recentLoading = false
  state.hydrated = state.recentHydrated = state.synced = false
  state.recentError = ""
  state.recent = []
  state.rows = []
  state.pending = []
  state.pageRows = []
  state.pageHydrated = false
  state.nextCursor = ""
  state.hasMore = false
  state.total = 0
  state.pageTotal = 0
  state.page = 1
}

function clearAndRefresh(): void {
  clear()
  if (sessionActive) {
    void reconcileRecent()
    scheduleReconcile(0)
  }
}

function setSessionActive(active: boolean): void {
  sessionActive = active
  if (!active) {
    window.clearTimeout(reconcileTimer)
    reconcileTimer = 0
    clear()
    state.filters = emptyFilters()
    state.followingLive = true
    state.error = ""
    return
  }
  void reconcileRecent()
  void reconcile(false).catch(() => undefined)
  if (state.mode === "pagination") void loadPage(state.page, false).catch(() => undefined)
}

function start(): void {
  if (started) return
  started = true
  unsubscribe = eventBus.subscribe("mcp.calls", handle)
  stopStatus = watch(
    () => [eventBus.topicReady("mcp.calls"), eventBus.state.transport, eventBus.state.resumeEpoch] as const,
    ([ready, transport, resumeEpoch], [wasReady, previousTransport, previousResumeEpoch]) => {
      if (!ready) {
        recentReady = rowsReady = pageReady = false
        setSynced(false)
        return
      }
      if (!wasReady || transport !== previousTransport || resumeEpoch !== previousResumeEpoch) {
        recentReady = rowsReady = pageReady = false
        setSynced(false)
        void reconcileRecent()
        scheduleReconcile(0)
      }
    },
  )
}

function stop(): void {
  if (!started) return
  started = false
  unsubscribe?.()
  unsubscribe = undefined
  stopStatus?.()
  stopStatus = undefined
  window.clearTimeout(reconcileTimer)
  reconcileTimer = 0
}

export const callStore = {
  state: readonly(state),
  start,
  stop,
  setSessionActive,
  refresh: async () => {
    await Promise.all([reconcileRecent(), state.mode === "pagination" ? loadPage(state.page, true) : reconcile(true)])
  },
  ensure: () => reconcile(false),
  loadMore,
  setMode,
  setFilters,
  setPage,
  setPageSize,
  setRelativeTime,
  setFollowingLive,
  applyPending,
  leaveView,
  remove,
  clear: clearAndRefresh,
}
