import { defineStore } from "pinia"
import { panelPinia } from "@/shared/state/pinia"
import { readonly, watch, type WatchStopHandle } from "vue"

import { settingsApi, type SettingsState } from "@/shared/api/settings"
import { eventBus, type BusEvent } from "@/shared/events/bus"

const useState = defineStore("settings", { state: () => ({ data: {
  value: null as SettingsState | null,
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
let eventEpoch = 0
let acceptedEpoch = 0
let reconcileTimer = 0

function liveTransport(): boolean {
  return sessionActive && eventBus.topicReady("management.events")
}

function setSynced(value: boolean): void {
  state.synced = value && liveTransport() && state.hydrated
}

function accept(value: SettingsState, authoritative = true): void {
  // A saved or realtime-authoritative revision supersedes a pending older GET.
  acceptedEpoch += 1
  state.loading = false
  state.error = ""
  if (state.value?.revision !== value.revision) state.value = value
  state.hydrated = true
  if (authoritative) setSynced(true)
}

function scheduleReconcile(delay = 25): void {
  window.clearTimeout(reconcileTimer)
  reconcileTimer = window.setTimeout(() => {
    reconcileTimer = 0
    void reconcile(false).catch(() => undefined)
  }, delay)
}

function handle(event: BusEvent): void {
  if (!sessionActive) return
  eventEpoch += 1
  if (event.type === "settings.updated") {
    const data = event.data as Partial<SettingsState> | null
    if (data && typeof data.revision === "string" && data.management && data.terminal && data.browser && data.github && data.gitlab && data.analysis) {
      accept(data as SettingsState, false)
      return
    }
  }
  if (event.type === "snapshot") {
    setSynced(false)
    scheduleReconcile(0)
  }
}

async function reconcile(notifyErrors = false): Promise<SettingsState> {
  const run = ++requestRun
  const startedAtEpoch = eventEpoch
  const startedAtAcceptedEpoch = acceptedEpoch
  state.loading = true
  state.error = ""
  try {
    const value = await settingsApi.settings({ notifyErrors })
    if (run !== requestRun || startedAtAcceptedEpoch !== acceptedEpoch) return state.value ?? value
    if (startedAtEpoch !== eventEpoch) {
      scheduleReconcile(0)
      return state.value ?? value
    }
    accept(value)
    return value
  } catch (caught) {
    if (run === requestRun && startedAtAcceptedEpoch === acceptedEpoch) {
      state.error = caught instanceof Error ? caught.message : "Unable to load settings"
      setSynced(false)
    }
    throw caught
  } finally {
    if (run === requestRun && startedAtAcceptedEpoch === acceptedEpoch) state.loading = false
  }
}

function setSessionActive(active: boolean): void {
  sessionActive = active
  if (!active) {
    requestRun += 1
    window.clearTimeout(reconcileTimer)
    reconcileTimer = 0
    state.value = null
    state.loading = false
    state.hydrated = false
    state.synced = false
    state.error = ""
    return
  }
  void reconcile(false).catch(() => undefined)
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

export const settingsStore = {
  state: readonly(state),
  start,
  stop,
  setSessionActive,
  refresh: () => reconcile(true),
  ensure: () => reconcile(false),
  accept,
}
