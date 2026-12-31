export interface McpServiceDescriptor {
  id: string
  name: string
  group: string
  connected: boolean
  mcp_path: string
  /** Granted by the administrative API for trusted origins only. */
  guidance_available?: boolean
}
