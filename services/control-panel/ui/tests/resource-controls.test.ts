import { describe, expect, test } from "bun:test"
import { validated, editValues, empty } from "../src/features/resource-controls/model"
import type { ResourceView } from "../src/shared/api/resource-contracts"

const values = { cpu_millicores: 2000, memory_mib: 1536, pids_limit: 256, shm_mib: 256 }
const view: ResourceView = { target:"provider-chromium",node:"site",saved:null,observed:null,apply_available:false,shm_change:"recreate" }
describe("container resource drafts", () => {
  test("does not inject site defaults or treat unknowns as unlimited", () => {
    expect(editValues(view)).toEqual(empty())
    expect(validated(editValues(view))).toBeNull()
  })
  test("keeps effective and draft values independent", () => {
    const current = { ...view, saved:{revision:1,limits:values}, observed:{...values,memory_mib:16384} }
    const form = editValues(current)
    form.memory_mib = 1024
    expect(current.observed.memory_mib).toBe(16384)
    expect(current.saved.limits.memory_mib).toBe(1536)
  })
  test("rejects decimals, accidental zero, excess shm and non-finite sizes", () => {
    for (const change of [{cpu_millicores:0.1},{pids_limit:0},{shm_mib:1600},{memory_mib:Infinity}])
      expect(validated({...values,...change})).toBeNull()
    expect(validated(values)).toEqual(values)
  })
})
