const states = {
  call: ["success", "error"],
  job: ["running", "cancelling", "completed", "failed", "interrupted", "cancelled", "timed_out"],
  delivery: ["disabled", "idle", "sending", "delivered", "retrying", "error"],
  level: ["debug", "info", "warn", "error"],
  connection: ["idle", "connecting", "connected", "reconnecting", "mock", "disabled", "error", "partial"],
  auth: ["github_token", "github_app", "private_token", "bearer", "job_token", "grafana_service_token", "signoz_api_key", "waylane_api_key", "coolify_api_token"],
} satisfies Record<string, readonly string[]>

export type StatusFamily = keyof typeof states
export function statusLabelKey(family: StatusFamily, value: unknown): string {
  return typeof value === "string" && states[family].includes(value)
    ? `statusLabels.${family}.${value}` : "statusLabels.unknown"
}
