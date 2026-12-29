import { defineStore } from "pinia"
import { panelPinia } from "@/shared/state/pinia"
import { readonly, watch, type WatchStopHandle } from "vue"

import { accountsApi, isAccountRecord, type AccountRecord } from "@/shared/api/accounts"
import { eventBus, type BusEvent } from "@/shared/events/bus"

const useState = defineStore("provider-accounts", { state: () => ({ data: {
  accounts: [] as AccountRecord[],
  loading: false,
  error: "",
  hydrated: false,
  synced: false,
} }) })
const state = useState(panelPinia).data

let started = false
let sessionActive = false
let unsubscribe: undefined | (() => void)
let stopStatus: WatchStopHandle | undefined
let requestRun = 0
let activeProvider: AccountRecord["provider"] | undefined
let eventEpoch = 0
let mutationEpoch = 0
let reconcileTimer = 0

const identity = (provider: string, id: string) => `${provider}:${id}`
const recordIdentity = (record: AccountRecord) => identity(record.provider, record.id)

function liveTransport(): boolean {
  return sessionActive && eventBus.topicReady("management.events")
}

function setSynced(value: boolean): void {
  state.synced = value && liveTransport() && state.hydrated
}

function upsert(record: AccountRecord): void {
  const key = recordIdentity(record)
  const current = state.accounts.find(item => recordIdentity(item) === key)
  if (current && current.updated_at > record.updated_at) return
  mutationEpoch += 1
  state.accounts = current
    ? state.accounts.map(item => recordIdentity(item) === key ? record : item)
    : [record, ...state.accounts]
}

function remove(provider: string, id: string): void {
  const key = identity(provider, id)
  mutationEpoch += 1
  state.accounts = state.accounts.filter(item => recordIdentity(item) !== key)
}

function scheduleReconcile(delay = 25): void {
  window.clearTimeout(reconcileTimer)
  reconcileTimer = window.setTimeout(() => {
    reconcileTimer = 0
    void reconcile().catch(() => undefined)
  }, delay)
}

function handle(event: BusEvent): void {
  if (!sessionActive) return
  eventEpoch += 1
  if (event.type === "snapshot") {
    setSynced(false)
    scheduleReconcile(0)
    return
  }
  const data = event.data && typeof event.data === "object" ? event.data as Record<string, unknown> : {}
  if (event.type === "account.created" || event.type === "account.updated") {
    if (isAccountRecord(data)) upsert(data)
    else { setSynced(false); scheduleReconcile(0) }
  } else if (event.type === "account.deleted") {
    if (typeof data.id === "string" && typeof data.provider === "string") remove(data.provider, data.id)
    else { setSynced(false); scheduleReconcile(0) }
  }
  // A delta cannot repair an earlier subscription gap.
}

async function reconcile(notifyErrors = false): Promise<void> {
  const run = ++requestRun
  const startedAtEpoch = eventEpoch
  const startedAtMutationEpoch = mutationEpoch
  state.loading = true
  state.error = ""
  try {
    const provider = activeProvider
    const response = await accountsApi.accounts({ notifyErrors }, provider)
    if (run !== requestRun) return
    if (startedAtEpoch !== eventEpoch || startedAtMutationEpoch !== mutationEpoch) {
      // A server-confirmed create/delete or realtime delta outranks an older snapshot.
      scheduleReconcile(0)
      return
    }
    if (provider && response.accounts.some(row => row.provider !== provider)) {
      throw new Error("Unexpected account owner")
    }
    const unavailable = new Set(response.unavailable_providers ?? [])
    const untouched = state.accounts.filter(row =>
      provider ? row.provider !== provider : unavailable.has(row.provider))
    state.accounts = [...untouched, ...response.accounts]
    state.hydrated = true
    setSynced(unavailable.size === 0)
  } catch (caught) {
    if (run !== requestRun) return
    if (startedAtEpoch !== eventEpoch || startedAtMutationEpoch !== mutationEpoch) {
      scheduleReconcile(0)
      return
    }
    state.error = caught instanceof Error ? caught.message : "Unable to load accounts"
    setSynced(false)
    throw caught
  } finally {
    if (run === requestRun) state.loading = false
  }
}

function setSessionActive(active: boolean): void {
  sessionActive = active
  if (!active) {
    activeProvider = undefined
    requestRun += 1
    window.clearTimeout(reconcileTimer)
    reconcileTimer = 0
    state.accounts = []
    state.loading = false
    state.hydrated = false
    state.synced = false
    state.error = ""
    return
  }
  void reconcile().catch(() => undefined)
}

function start(): void {
  if (started) return
  started = true
  unsubscribe = eventBus.subscribe("management.events", handle)
  stopStatus = watch(
    () => [eventBus.topicReady("management.events"), eventBus.state.transport, eventBus.state.resumeEpoch] as const,
    ([ready, transport, resumeEpoch], [wasReady, previousTransport, previousResumeEpoch]) => {
      if (!ready) {
        setSynced(false)
        return
      }
      if (!wasReady || transport !== previousTransport || resumeEpoch !== previousResumeEpoch) {
        setSynced(false)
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

export const accountStore = {
  state: readonly(state),
  start,
  stop,
  setSessionActive,
  refresh(provider?: AccountRecord["provider"]) {
    if (activeProvider !== provider) setSynced(false)
    activeProvider = provider
    return reconcile(true)
  },
  release(provider?: AccountRecord["provider"]) {
    if (!provider || provider !== activeProvider) return
    activeProvider = undefined
    requestRun += 1
    state.loading = false
    state.error = ""
    setSynced(false)
  },
  upsert,
  remove,
}
