import { jsonBody, request } from "./transport"
import { requireWorkspaceCapacity, type WorkspaceCapacity, type WorkspaceCapacityUpdate } from "./workspace-capacity-contract"

const endpoint = "/api/workspace-capacity"
const options = { notifyErrors: false }

export const workspaceCapacityApi = {
  async read(signal: AbortSignal): Promise<WorkspaceCapacity> {
    return requireWorkspaceCapacity(await request<unknown>(endpoint, { signal }, options))
  },
  async update(update: WorkspaceCapacityUpdate, signal: AbortSignal): Promise<WorkspaceCapacity> {
    const init = { method: "PUT", body: jsonBody(update), signal }
    return requireWorkspaceCapacity(await request<unknown>(endpoint, init, options))
  },
}
