import { computed, ref, shallowRef, watch, type Ref } from "vue"
import { gatewayCallsApi } from "@/shared/api/calls"
import type { CallActor } from "@/shared/api/gateway-actors"

/** Opt-in, session-local attribution lookup. No attribution in the WS or body requests. */
export function useCallActors(records: Ref<{ id: number }[]>, active: Ref<boolean>) {
  const enabled = ref(false)
  const actors = shallowRef(new Map<number, CallActor | null>())
  const failed = ref(false)
  let node: string | null = null
  const requested = computed(() => active.value && enabled.value ? records.value.map(r => r.id).join(",") : "")
  watch(active, on => { if (!on) enabled.value = false }, { flush: "sync" })
  watch([enabled, requested], async ([show, ids], _, onCleanup) => {
    failed.value = false
    if (!show || !ids) { actors.value = new Map(); node = null; return }
    const controller = new AbortController()
    onCleanup(() => controller.abort())
    const known = actors.value
    const retained = new Map<number, CallActor | null>()
    const missing: number[] = []
    for (const id of ids.split(",").map(Number)) {
      if (known.has(id)) retained.set(id, known.get(id) ?? null)
      else missing.push(id)
    }
    actors.value = retained
    try {
      for (let start = 0; start < missing.length; start += 100) {
        const batch = await gatewayCallsApi.actors(missing.slice(start, start + 100), controller.signal)
        if (controller.signal.aborted) return
        if (node !== null && batch.node !== node) throw new Error("Node changed")
        node = batch.node
        const update = new Map(actors.value)
        for (const row of batch.records) update.set(row.id, row.actor)
        actors.value = update
      }
    } catch { if (!controller.signal.aborted) { actors.value = new Map(); failed.value = true } }
  }, { flush: "sync" })
  return { enabled, actors, failed }
}
