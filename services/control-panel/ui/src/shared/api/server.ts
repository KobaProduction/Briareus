import type { FileEntry, FileListing, FileDeletion, WorkspaceStatistics, TerminalState, TerminalJobState, TerminalJob, TerminalJobDeletion, TerminalWorkspaceDeletion, TerminalCleanup } from "./server-contracts"
import type { DashboardSnapshotMeta } from "./dashboard"
import { request } from "./transport"
import { sessionRequest, invalidateIdentity } from "@/shared/auth/identity"
export type { FileEntry, ContainerResources, TerminalState, TerminalJobState, TerminalStatus } from "./server-contracts"

export interface FilesState {
  listing: FileListing
  current_path: string
  parent_path: string
  stats: WorkspaceStatistics
  stats_meta: DashboardSnapshotMeta
}

async function downloadFile(path: string): Promise<void> {
  const response = await sessionRequest(`/api/files/download?path=${encodeURIComponent(path)}`)
  if (response.status === 401) await invalidateIdentity()
  if (!response.ok) throw new Error(`File download failed: ${response.status}`)
  const url = URL.createObjectURL(await response.blob())
  const link = document.createElement("a")
  link.href = url
  link.download = path.split("/").pop() || "download"
  link.click()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export const serverApi = {
  files: (path = "", offset = 0, limit = 200): Promise<FilesState> => request(`/api/files?path=${encodeURIComponent(path)}&offset=${offset}&limit=${limit}`),
  uploadFile: (path: string, file: File, overwrite = false): Promise<FileEntry> => { const body = new FormData(); body.set("path", path); body.set("overwrite", String(overwrite)); body.set("file", file); return request("/api/files/upload", { method: "POST", body }) },
  mkdir: (path: string, name: string): Promise<FileEntry> => { const body = new FormData(); body.set("path", path); body.set("name", name); return request("/api/files/mkdir", { method: "POST", body }) },
  deleteFile: (path: string, recursive = false): Promise<FileDeletion> => request(`/api/files?path=${encodeURIComponent(path)}&recursive=${recursive}`, { method: "DELETE" }),
  downloadFile,
  terminal: (): Promise<TerminalState> => request("/api/terminal"),
  terminalJob: (id: string): Promise<TerminalJobState> => request(`/api/terminal/jobs/${encodeURIComponent(id)}`),
  cancelTerminalJob: (id: string): Promise<TerminalJob> => request(`/api/terminal/jobs/${encodeURIComponent(id)}/cancel`, { method: "POST", body: "{}" }),
  deleteTerminalJob: (id: string): Promise<TerminalJobDeletion> => request(`/api/terminal/jobs/${encodeURIComponent(id)}`, { method: "DELETE" }),
  cleanupTerminalJobs: (hours = 168): Promise<TerminalCleanup> => request(`/api/terminal/jobs/cleanup?older_than_hours=${hours}`, { method: "POST", body: "{}" }),
  deleteWorkspace: (id: string): Promise<TerminalWorkspaceDeletion> => request(`/api/terminal/workspaces/${encodeURIComponent(id)}`, { method: "DELETE" }),
}
