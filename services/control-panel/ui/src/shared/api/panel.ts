import type { McpServiceDescriptor } from "@/shared/services/types"
import { runtimeConfig } from "@/shared/config/runtime"
import { request, type RequestOptions } from "./transport"

export interface SessionState {
  authenticated: boolean
  username: string | null
  subject: string | null
}
export interface NavigationItem { id: string; label: string; enabled: boolean }
export interface ControlPanelNode { id: string; hostname: string; origin: string }
export interface ControlPanelBootstrap { product: string; environment: string; node: ControlPanelNode; navigation: NavigationItem[]; services: McpServiceDescriptor[]; checked_at: string }

const previewBootstrap: ControlPanelBootstrap = {
  product: "Briareus", environment: "frontend-preview",
  node: { id: "preview", hostname: "preview.localhost", origin: "http://preview.localhost" },
  services: [
    {id:"playwright",name:"Playwright",group:"web",connected:true,mcp_path:"/web/playwright/mcp"},
    {id:"server",name:"Server",group:"infrastructure",connected:true,mcp_path:"/infrastructure/server/mcp"},
    {id:"github",name:"GitHub",group:"svc",connected:true,mcp_path:"/svc/github/mcp"},
    {id:"gitlab",name:"GitLab",group:"svc",connected:false,mcp_path:"/svc/gitlab/mcp"},
    {id:"grafana",name:"Grafana",group:"observability",connected:false,mcp_path:"/observability/grafana/mcp"},
    {id:"signoz",name:"SigNoz",group:"observability",connected:true,mcp_path:"/observability/signoz/mcp"},
    {id:"waylane",name:"WayLane",group:"infrastructure",connected:false,mcp_path:"/infrastructure/waylane/mcp"},
    {id:"coolify",name:"Coolify",group:"infrastructure",connected:false,mcp_path:"/infrastructure/coolify/mcp"},
    {id:"serena",name:"Serena",group:"server",connected:true,mcp_path:"/server/serena/mcp"},
    {id:"skills-manager",name:"Skills Manager",group:"knowledge",connected:true,mcp_path:"/knowledge/skills-manager/mcp"},
    {id:"analysis-g",name:"Analyzer-G",group:"analysis",connected:true,mcp_path:"/analysis/analysis-g/mcp"},
    {id:"analysis-r",name:"Analyzer-R",group:"analysis",connected:true,mcp_path:"/analysis/analysis-r/mcp"},
    {id:"ghidra",name:"Ghidra",group:"analysis",connected:true,mcp_path:"/analysis/ghidra/mcp"},
    {id:"radare2",name:"radare2",group:"analysis",connected:true,mcp_path:"/analysis/radare2/mcp"},
  ].map(service => ({ ...service, guidance_available: true })),
  checked_at: new Date().toISOString(),
  navigation: [
    { id: "overview", label: "Overview", enabled: true }, { id: "accounts", label: "Accounts", enabled: true },
    { id: "calls", label: "MCP Calls", enabled: true }, { id: "files", label: "Files", enabled: true },
    { id: "terminal", label: "Terminal", enabled: true }, { id: "browser", label: "Browser", enabled: true },
    { id: "analysis", label: "Analysis", enabled: true },
    { id: "settings", label: "Settings", enabled: true },
  ],
}

export const panelApi = {
  session: (): Promise<SessionState> => runtimeConfig.preview ? Promise.resolve({ authenticated: true, username: "preview", subject: null }) : request("/api/identity", {}, { notifyErrors: false }),
  bootstrap: (options: RequestOptions = {}): Promise<ControlPanelBootstrap> => runtimeConfig.preview ? Promise.resolve(previewBootstrap) : request("/api/bootstrap", {}, options),
}
