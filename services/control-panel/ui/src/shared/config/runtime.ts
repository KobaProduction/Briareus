export type EventTransportMode = "mock" | "websocket" | "hybrid"
export interface ControlPanelUiRuntimeConfig {
  preview: boolean
  telemetry: { enabled: boolean; endpoint: string; sampleRate: number }
  events: { mode: EventTransportMode; url: string }
}
declare global { interface Window { __BRIAREUS_CONTROL_PANEL_UI_CONFIG__?: Partial<ControlPanelUiRuntimeConfig> & { telemetry?: Partial<ControlPanelUiRuntimeConfig["telemetry"]>; events?: Partial<ControlPanelUiRuntimeConfig["events"]> } } }
const raw = window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__
// Only the explicitly selected loopback Rust UI rig can override the static
// preview config during Vite development. Production builds cannot enable it.
const localConnected = import.meta.env.DEV && /^http:\/\/127\.0\.0\.1:[0-9]{2,5}$/.test(import.meta.env.VITE_CONTROL_PANEL_DEV_BACKEND ?? "")
export const runtimeConfig: ControlPanelUiRuntimeConfig = {
  preview: localConnected ? false : raw?.preview ?? false,
  telemetry: {
    enabled: localConnected ? false : raw?.telemetry?.enabled ?? true,
    endpoint: raw?.telemetry?.endpoint ?? "/api/telemetry",
    sampleRate: raw?.telemetry?.sampleRate ?? 1,
  },
  events: {
    mode: localConnected ? "websocket" : raw?.events?.mode ?? "hybrid",
    url: raw?.events?.url ?? "/api/realtime",
  },
}
