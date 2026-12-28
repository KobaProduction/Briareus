import { jsonBody, request } from "./transport"

export type Plan = { mode: "idle" | "interval"; seconds: number } | { mode: "once"; at: number } | { mode: "cron"; expression: string }
export type Action = "run" | "cancel" | "edit"
export interface Job {
  owner: string
  id: string
  kind: string
  resource_id: string
  plan: Plan
  status: string
  revision: number
  run_at: number
  locked_until?: number
  last_error?: string
}
export interface Run {
  started_at: number
  finished_at: number
  attempt: number
  outcome: string
  error?: string
}
const path = (job: Job) => "/api/scheduler/" + encodeURIComponent(job.owner) + "/" + encodeURIComponent(job.id)
export const schedulerApi = {
  list: () => request<{jobs: Job[]; unavailable: string[]}>("/api/scheduler"),
  history: (job: Job) => request<{runs: Run[]}>(path(job)),
  change: (job: Job, action: Action, plan?: Plan) => request<{ok: boolean}>(path(job), {
    method: "POST", body: jsonBody({ revision: job.revision, command: { action, plan } }),
  }, { notifyErrors: false }),
}
