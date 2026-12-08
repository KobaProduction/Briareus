// Compatibility surface for existing consumers. Domain modules own the
// request/response contracts and share one HTTP/auth transport.
import { panelApi } from "./panel"
import { dashboardApi } from "./dashboard"
import { accountsApi } from "./accounts"
import { callsApi } from "./calls"
import { serverApi } from "./server"
import { analysisApi } from "./analysis"
import { browserApi, browserManagementApi } from "./browser"
import { settingsApi } from "./settings"

export * from "./panel"
export * from "./dashboard"
export * from "./accounts"
export * from "./calls"
export * from "./server"
export * from "./analysis"
export * from "./browser"
export * from "./settings"
export type { RequestOptions } from "./transport"

export const controlPanelApi = {
  ...panelApi,
  ...dashboardApi,
  ...accountsApi,
  ...callsApi,
  ...serverApi,
  ...analysisApi,
  ...browserApi,
  ...browserManagementApi,
  ...settingsApi,
}
