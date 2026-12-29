import { computed, ref, watch, type Ref } from "vue"
import type { SessionState } from "@/shared/api/panel"

// Discovery may temporarily lose a running Hand. Keep the existing editor
// mounted only while the same authenticated subject stays on this service.
export function useEditorAvailability(service: Readonly<Ref<string | null>>,
  session: Readonly<Ref<SessionState | null>>, available: Readonly<Ref<boolean>>) {
  const editorOwner = computed(() => {
    const id = service.value
    const user = session.value
    return (id === "ghidra" || id === "analysis-g") && user?.authenticated && user.subject
      ? JSON.stringify([user.subject, id]) : null
  })
  const mountedEditor = ref<string | null>(null)
  watch([editorOwner, available], ([owner, connected]) => {
    if (connected || owner !== mountedEditor.value) mountedEditor.value = connected ? owner : null
  }, { immediate: true, flush: "sync" })
  const retainEditor = computed(() => !!editorOwner.value && editorOwner.value === mountedEditor.value)
  return { editorOwner, retainEditor }
}
