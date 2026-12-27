import { onBeforeUnmount, onMounted, ref, watch } from "vue"
import { eventBus } from "@/shared/events/bus"
import { controlPanelApi, type AnalysisState } from "@/shared/api/control-panel"

import { overviewReader } from "./overview-state"

export function useOverview(apply: (next: AnalysisState) => void) {
  const stale = ref(false)
  const failed = ref(false)
  const reader = overviewReader(() => controlPanelApi.analysis(), next => {
    failed.value = false
    stale.value = next.meta.stale === true || next.meta.status === "error" || !Array.isArray(next.overview.projects)
    apply(next)
  }, () => { failed.value = true; stale.value = true })
  let unsubscribe: (() => void) | undefined
  onMounted(() => {
    unsubscribe = eventBus.subscribe("management.events", event => {
      if (["analysis.overview.changed", "snapshot", "reconcile"].includes(event.type)) void reader.load()
    })
    void reader.load()
  })
  watch(() => eventBus.state.resumeEpoch, () => void reader.load())
  watch(() => eventBus.topicReady("management.events"), ready => {
    if (ready) void reader.load()
    else stale.value = true
  })
  onBeforeUnmount(() => { reader.close(); unsubscribe?.() })
  return { stale, failed, reload: reader.load }
}
