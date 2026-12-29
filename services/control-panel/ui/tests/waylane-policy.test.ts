import { expect, test } from "bun:test"
import type { WaylanePolicy } from "../src/shared/api/waylane"
import { draftFrom, prepareUpdate, deviceDraft } from "../src/features/waylane-policy/model"

const uuid = "00000000-0000-4000-8000-000000000001"
const origin = "https://feed.example.test"
const testDevice = {
  subscription_uuid: uuid, feed_origin: origin, user_agent: "Test/1",
  hwid_set: true, allow_registration: false,
}
const policy: WaylanePolicy = {
  revision: 3, updated_at: "2026-01-01T00:00:00Z",
  nodes: { [uuid]: ["reconnect"] }, test: testDevice, devices: { mobile: testDevice },
}

test("WayLane preserves hidden identifiers only for an existing profile, origin and subscription", () => {
  const draft = draftFrom(policy)
  expect(draft.devices[0]!.hwid).toBe("")
  const update = prepareUpdate(policy, draft, uuid)!
  expect(update.expected_revision).toBe(3)
  expect(update.updated_at).toBe(policy.updated_at)
  expect(update.test?.hwid).toBeNull()
  expect(update.devices.mobile?.hwid).toBeNull()
  expect(update.test).not.toHaveProperty("hwid_set")
  expect(prepareUpdate(policy, draft, null)).toBeNull()
  expect(prepareUpdate(policy, draft, uuid.replace(/1$/, "2"))).toBeNull()
  draft.devices[1]!.alias = "changed"
  expect(prepareUpdate(policy, draft, uuid)).toBeNull()
  draft.devices[1]!.hwid = "test-only"
  expect(prepareUpdate(policy, draft, uuid)?.devices.changed?.hwid).toBe("test-only")
  draft.devices[0]!.feed_origin = "https://other.example.test"
  expect(prepareUpdate(policy, draft, uuid)).toBeNull()
})

test("WayLane rejects duplicate nodes, devices, invalid feed origins and ungranted actions", () => {
  const draft = draftFrom(policy)
  draft.nodes.push({ id: uuid, operations: ["rename"] })
  expect(prepareUpdate(policy, draft, uuid)).toBeNull()
  draft.nodes.pop()
  draft.nodes[0]!.operations = []
  expect(prepareUpdate(policy, draft, uuid)).toBeNull()
  draft.nodes = []
  draft.devices.push({ ...draft.devices[1]! })
  expect(prepareUpdate(policy, draft, uuid)).toBeNull()
  draft.devices.pop()
  for (const address of ["http://feed.example.test", origin + "/secret", origin + "?signed=1"]) {
    draft.devices[1]!.feed_origin = address
    draft.devices[1]!.hwid = "fixture-only"
    expect(prepareUpdate(policy, draft, uuid)).toBeNull()
  }
  expect(deviceDraft("phone").allow_registration).toBe(false)
  expect(prepareUpdate(policy, { nodes: [], devices: [] }, null)).toEqual({
    expected_revision: 3, updated_at: policy.updated_at, nodes: {}, test: null, devices: {},
  })
})
