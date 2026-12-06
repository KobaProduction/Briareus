import type { AccountRecord } from "@/shared/api/accounts"

export const providerAuthTypes = {
  github: ["github_token", "github_app"],
  gitlab: ["private_token", "bearer", "job_token"],
  grafana: ["grafana_service_token"],
  signoz: ["signoz_api_key"],
  coolify: ["coolify_api_token"],
} satisfies Record<AccountRecord["provider"], string[]>
