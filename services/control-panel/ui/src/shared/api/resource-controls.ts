import { request, jsonBody } from "./transport"
import type { ResourceTarget, ResourceView, Limits } from "./resource-contracts"
const path = (target: ResourceTarget) => `/api/resource-controls/${target}`
export const resourceApi = {
  read: (target: ResourceTarget) => request<ResourceView>(path(target)),
  save: (target: ResourceTarget, expected_revision: number, limits: Limits) =>
    request<{ revision: number; status: "saved_not_applied" }>(path(target), {
      method: "PUT", body: jsonBody({ expected_revision, limits }),
    }),
  apply: (target: ResourceTarget, expected_revision: number, expected_head: string) =>
    request<{ status: "submitted_not_verified" }>(`${path(target)}/apply`, {
      method: "POST", body: jsonBody({ expected_revision, expected_head }),
    }),
}
