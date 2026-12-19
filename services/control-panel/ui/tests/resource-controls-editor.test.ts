import { expect,test } from "bun:test"
import { effectScope,nextTick } from "vue"
import { useResourceEditor } from "../src/features/resource-controls/useResourceEditor"
import type { Limits,ResourceTarget,ResourceView } from "../src/shared/api/resource-contracts"

const values = {cpu_millicores:1500,memory_mib:1536,pids_limit:300,shm_mib:128}
const initial = (target:ResourceTarget):ResourceView => ({
  node:"fixture",target,saved:null,observed:null,apply_available:false,shm_change:"recreate",
})
const persisted = (revision:number) => ({revision,status:"saved_not_applied" as const})
test("save persists selected target and revision but never populates observed limits", async () => {
  const calls:unknown[]=[]
  const scope=effectScope()
  const e=scope.run(() => useResourceEditor({
    read:async t=>initial(t),
    save:async (t,rev,limits) => { calls.push([t,rev,limits]);return persisted(rev+1) },
  }))!
  await nextTick()
  e.fields.value=values; await e.save()
  expect(calls).toEqual([["provider-chromium",0,values]])
  expect(e.view.value?.saved?.revision).toBe(1)
  expect(e.view.value?.observed).toBe(null)
  expect(e.notice.value).toBe("saved")
  scope.stop()
})
test("response from previous target cannot overwrite a newly selected target",async () => {
  const delayed=Promise.withResolvers<ReturnType<typeof persisted>>()
  const scope=effectScope()
  const e=scope.run(() => useResourceEditor({
    read:async t=>initial(t),save:async () => delayed.promise,
  }))!
  await nextTick()
  e.fields.value=values; const saving=e.save()
  e.target.value="hand-server"; await nextTick()
  delayed.resolve(persisted(1)); await saving
  expect(e.view.value?.target).toBe("hand-server")
  expect(e.view.value?.saved).toBe(null)
  scope.stop()
})
test("conflict is shown without discarding edited values or advancing revision",async () => {
  const scope=effectScope()
  const e=scope.run(() => useResourceEditor({
    read:async t=>({...initial(t),saved:{revision:7,limits:values}}),
    save:async () => { throw new Error("conflict") },
  }))!
  await nextTick()
  const changed:Limits={...values,shm_mib:512}
  e.fields.value=changed; await e.save()
  expect(e.notice.value).toBe("saveFailed")
  expect(e.fields.value).toEqual(changed)
  expect(e.view.value?.saved?.revision).toBe(7)
  scope.stop()
})

test("apply is fenced to saved fields and source head, keeps runtime evidence unchanged",async () => {
  const calls:unknown[]=[]
  const scope=effectScope()
  const e=scope.run(() => useResourceEditor({
    read:async t=>({...initial(t),saved:{revision:7,limits:values},observed:{...values,memory_mib:8192},
      source_revision:"a".repeat(40),apply_available:true}),
    save:async () => persisted(8),
    apply:async (t, rev, head) => { calls.push([t,rev,head]);return {status:"submitted_not_verified" as const} },
  }))!
  await nextTick()
  e.fields.value={...values,pids_limit:123}
  await e.apply()
  expect(calls).toEqual([])
  e.fields.value=values
  await e.apply()
  expect(calls).toEqual([["provider-chromium",7,"a".repeat(40)]])
  expect(e.view.value?.stage).toBe("pending_rollout")
  expect(e.view.value?.observed?.memory_mib).toBe(8192)
  expect(e.canApply.value).toBe(false)
  scope.stop()
})
