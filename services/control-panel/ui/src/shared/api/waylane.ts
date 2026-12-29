import { jsonBody, request } from "./transport"

export const nodeOperations = ["rename", "reconnect", "assign_xray"] as const
export type NodeOperation = typeof nodeOperations[number]
interface Device {
  subscription_uuid: string
  feed_origin: string
  user_agent: string
  allow_registration: boolean
}
export type WaylaneDevice = Device & { hwid_set: boolean }
export type WaylaneDeviceUpdate = Device & { hwid: string | null }
interface Policy<T> {
  updated_at: string
  nodes: Record<string, NodeOperation[]>
  test: T | null
  devices: Record<string, T>
}
export type WaylanePolicy = Policy<WaylaneDevice> & { revision: number }
export type WaylanePolicyUpdate = Policy<WaylaneDeviceUpdate> & { expected_revision: number }

const endpoint = (id: string) => `/api/accounts/waylane/${encodeURIComponent(id)}/policy`
export const waylaneApi = {
  read: (id: string): Promise<WaylanePolicy> => request(endpoint(id), {}, { notifyErrors: false }),
  update: (id: string, input: WaylanePolicyUpdate): Promise<WaylanePolicy> =>
    request(endpoint(id), { method: "PUT", body: jsonBody(input) }, { notifyErrors: false }),
}
