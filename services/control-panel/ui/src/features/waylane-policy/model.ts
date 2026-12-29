import type { NodeOperation, WaylaneDevice, WaylaneDeviceUpdate, WaylanePolicy, WaylanePolicyUpdate } from "@/shared/api/waylane"

export interface DeviceDraft {
  alias: string | null
  feed_origin: string
  user_agent: string
  allow_registration: boolean
  hwid: string
}

export interface PolicyDraft {
  nodes: { id: string; operations: NodeOperation[] }[]
  devices: DeviceDraft[]
}

export function deviceDraft(alias: string | null, device?: WaylaneDevice): DeviceDraft {
  return {
    alias, hwid: "", feed_origin: device?.feed_origin ?? "", user_agent: device?.user_agent ?? "",
    allow_registration: device?.allow_registration ?? false,
  }
}

export function draftFrom(policy: WaylanePolicy): PolicyDraft {
  return {
    nodes: Object.entries(policy.nodes).map(([id, operations]) => ({ id, operations: [...operations] })),
    devices: [
      ...(policy.test ? [deviceDraft(null, policy.test)] : []),
      ...Object.entries(policy.devices).map(([name, device]) => deviceDraft(name, device)),
    ],
  }
}

export function mayKeepHwid(policy: WaylanePolicy, row: DeviceDraft, subscription: string | null): boolean {
  const prior = row.alias === null ? policy.test :
    Object.hasOwn(policy.devices, row.alias) ? policy.devices[row.alias] : undefined
  return Boolean(prior?.hwid_set && prior.feed_origin === row.feed_origin.trim()
    && prior.subscription_uuid === subscription)
}

function httpsOrigin(value: string): boolean {
  try {
    const url = new URL(value)
    return value.length <= 512 && url.protocol === "https:" && url.origin === value
  } catch { return false }
}

const uuid = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i
export function prepareUpdate(policy: WaylanePolicy, draft: PolicyDraft, subscription: string | null): WaylanePolicyUpdate | null {
  const nodes: WaylanePolicyUpdate["nodes"] = Object.create(null)
  const devices: WaylanePolicyUpdate["devices"] = Object.create(null)
  let test: WaylaneDeviceUpdate | null = null
  if (draft.nodes.length > 512) return null
  for (const row of draft.nodes) {
    const id = row.id.trim().toLowerCase()
    if (!uuid.test(id) || Object.hasOwn(nodes, id) || !row.operations.length) return null
    nodes[id] = [...row.operations]
  }
  for (const row of draft.devices) {
    if (!subscription || !uuid.test(subscription) || !httpsOrigin(row.feed_origin.trim()) || !row.user_agent.trim()) return null
    if (!/^[ -~]{1,512}$/.test(row.user_agent.trim())) return null
    if (row.hwid.trim()) {
      if (!/^[ -~]{1,512}$/.test(row.hwid.trim())) return null
    } else if (!mayKeepHwid(policy, row, subscription)) return null
    const device = {
      subscription_uuid: subscription, feed_origin: row.feed_origin.trim(), user_agent: row.user_agent.trim(),
      allow_registration: row.allow_registration, hwid: row.hwid.trim() || null,
    }
    if (row.alias === null) {
      if (test) return null
      test = device
    } else {
      if (!/^[a-zA-Z0-9_-]{1,64}$/.test(row.alias) || Object.hasOwn(devices, row.alias)) return null
      devices[row.alias] = device
    }
  }
  if (Object.keys(devices).length > 32) return null
  return { expected_revision: policy.revision, updated_at: policy.updated_at, nodes, test, devices }
}
