import { onBeforeUnmount, type Ref } from "vue"
import { useI18n } from "vue-i18n"
import { confirmAction } from "@/shared/ui/confirmation"
import { controlPanelApi } from "@/shared/api/control-panel"
import { notifications } from "@/shared/notifications/bus"

function assignment(workers: unknown, project: string) {
  if (!project || !Array.isArray(workers)) return
  const matches = workers.filter(w => w?.project_id === project)
  if (matches.length !== 1) return
  const { worker_index: index, assignment_token: token } = matches[0]
  if (!Number.isSafeInteger(index) || index < 0 || typeof token !== "string" || !token) return
  return { index: index as number, token }
}

async function liveAssignment(project: string) {
  return assignment((await controlPanelApi.analysisWorkers()).workers, project)
}

// The project page owns the operation. Sorting and paging can unmount its row.
export function useProjectRestart(busy: Ref<boolean> | null, reload: () => Promise<void>) {
  const { t } = useI18n()
  let disposed = false
  onBeforeUnmount(() => { disposed = true })
  return async function restart(project: string, name: string, reopen: boolean, dirty: boolean, onRecovered?: () => void) {
    if (busy?.value || disposed || !project) return
    if (busy) busy.value = true
    try {
      // Snapshot tokens may reflect a transient busy state while a project opens.
      const before = await liveAssignment(project)
      if (disposed) return
      if (!before) { notifications.warning(t("ghLive.stale")); return }
      const { index, token } = before
      const warning = dirty ? "\n" + t("analysis.discardWorkbenchChanges") : ""
      const message = t(reopen ? "ghPolicy.confirmProject" : "ghPolicy.confirm", { index, name })
      await confirmAction(message + "\n" + t("ghPolicy.drain") + warning, async () => {
        if (disposed) throw Error(t("ghLive.stale"))
        const current = await liveAssignment(project)
        if (disposed || current?.index !== index || current.token !== token) {
          notifications.warning(t("ghLive.stale"))
          throw Error(t("ghLive.stale"))
        }
        const receipt = await controlPanelApi.recoverAnalysisWorker(index, token, project, reopen).catch(error => {
          if (error instanceof Error && "status" in error && error.status === 409) notifications.warning(t("ghPolicy.busy"))
          throw error
        })
        if (receipt.recovered !== true || receipt.worker_index !== index || receipt.previous_project_id !== project) {
          throw Error(t("ghLive.stale"))
        }
        if (!disposed) onRecovered?.()
        if (!reopen) { notifications.success(t("ghPolicy.restarted")); return }
        if (receipt.reopened === true) notifications.success(t("ghPolicy.projectRestarted", { name }))
        else notifications.warning(t("ghPolicy.reopenFailed", { name }))
      })
    } catch { /* The transport reports errors while reading the initial assignment. */ }
    finally {
      if (busy) busy.value = false
      if (!disposed) void reload()
    }
  }
}
