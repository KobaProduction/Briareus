import type { BrowserTabPolicy } from "./browser"

export interface BrowserPage {
  page_id: string
  favicon?: string
  label?: string
  title?: string
  url?: string
  page_agent_access?: boolean
}
export interface BrowserOperatorState {
  running?: boolean
  tab_policy?: BrowserTabPolicy
  selected_page_id?: string
  pages?: BrowserPage[]
  agent_access_enabled?: boolean
  developer_access_enabled?: boolean
  developer_access_effective?: boolean
  can_reopen_closed_tab?: boolean
  capabilities?: Record<string, boolean> | string[]
  viewport?: { width?: number; height?: number }
  viewport_revision?: number
  stream_id?: string
  color_scheme?: "system" | "light" | "dark"
}
export interface BrowserClipboardMessage {
  type: "clipboard"
  request_id: string
  page_id: string
  text: string
}
export interface BrowserConnectionDetails {
  state: "secure" | "insecure" | "insecure-broken" | "neutral" | "info" | "unknown"
  certificate?: { subject?: string; issuer?: string; protocol?: string; cipher?: string; valid_from?: number; valid_to?: number; network_error?: string }
}
export type SiteRow = { lastActivity?: number; managed?: boolean; id: string; page: string; host: string; title: string; active: boolean; count: number; expires: number; shared: number }
export type SiteAction = "list" | "timer" | "cookies"
export type SiteRequest = (row?: SiteRow, action?: SiteAction, minutes?: number) => Promise<SiteRow[]>

export type BrowserOperatorMessage =
  | { type: "site_cookies"; request_id: string; rows: SiteRow[] }
  | ({ type: "state"; request_id?: string } & BrowserOperatorState)
  | BrowserClipboardMessage
  | { type: "state_unavailable"; request_id?: string }
  | { type: "stream_unavailable"; page_id: string; stream_id: string }
  | { type: "connection_info"; request_id: string; page_id: string; info: BrowserConnectionDetails | null }
  | { type: "frame"; page_id: string; stream_id?: string; viewport_revision?: number; data: string; url?: string; metadata?: { deviceWidth?: number; deviceHeight?: number } }
  | { type: "navigation_complete"; request_id: string; page_id: string; url: string }
  | { type: "error"; request_id?: string; code?: string; message?: string; max_tabs?: number }

export type BrowserOperatorCommand =
  | { type: "site_cookies"; request_id: string; page_id?: string; host?: string; action: SiteAction; minutes: number }
  | { type: "refresh_state"; request_id?: string }
  | { type: "close_all_pages" | "clean_app" | "clean_browser" | "back" | "reload" }
  | { type: "reopen_closed_page"; request_id: string }
  | { type: "navigate"; url: string; page_id: string; request_id: string }
  | { type: "new_page"; url?: string }
  | { type: "select_page"; page_id: string; request_id?: string }
  | { type: "close_page"; page_id: string }
  | { type: "set_developer_access" | "set_agent_access"; allowed: boolean }
  | { type: "connection_info"; page_id: string; request_id: string; url: string }
  | { type: "clipboard_read"; page_id: string; request_id: string }
  | { type: "text"; page_id: string; text: string }
  | { type: "key"; page_id: string; key: string }
  | { type: "mouse"; page_id: string; event: string; x: number; y: number; button?: string; click_count?: number; buttons?: number; delta_x?: number; delta_y?: number }
