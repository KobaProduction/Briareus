import { expect, test } from "bun:test"
import { affectedModules, StatisticsQueue } from "../src/pages/services/analysis/ghidra/statistics-events"
import { moduleRows, coverageDelta, scopeFor, validSnapshot, patchStatistics, changedStatistics } from "../src/pages/services/analysis/ghidra/statistics"
import { isOpenSession, programPaths, projectRefresh } from "../src/pages/services/analysis/ghidra/program-paths"
import nativeSnapshot from "../../api/src/acceptance/statistics.json"
import type { ProjectStatistics } from "../src/shared/api/analysis"

function fixture(covered: number): ProjectStatistics {
  const counts = { functions: 10, covered, eligible: 8, hypothesis: covered, strong_hypothesis: 0,
    traced: 0, unclassified: 10-covered, invalid_evidence: 0, semantic_named: 6, unnamed: 2,
    entry: 1, forwarders: 1, coverage_percent: 100*covered/8, named_percent: 75 }
  return { project_id: "a", snapshot_version: "v", started_ms: 10, observed_ms: 30, complete: true,
    selected_programs: 1, modules: [{file_id:"file",path:"/Boot/main",counts}], excluded: [],
    unavailable: [], totals:{...counts, programs:1}, completed_copies:null }
}

test("remaining ignores special functions and progress needs the same complete module set", () => {
  const a = fixture(2), b = fixture(4)
  expect(moduleRows(a)[0]?.remaining).toBe(6)
  expect(coverageDelta(a,b)).toBe(2)
  expect(coverageDelta(a,{...b, complete:false})).toBeNull()
  expect(coverageDelta(a,{...b, project_id:"other"})).toBeNull()
  b.modules[0]!.file_id = "replacement"
  expect(coverageDelta(a,b)).toBeNull()
})

test("annotated exports count in project and module progress without inflating eligible coverage", () => {
  const old = fixture(2), next = fixture(2)
  for (const counts of [next.totals, next.modules[0]!.counts]) {
    counts.strong_hypothesis += 2
    counts.unclassified -= 2
  }
  expect(coverageDelta(old, next)).toBe(2)
  const row = moduleRows(next)[0]!
  expect(row.all_covered).toBe(4)
  expect(row.special_covered).toBe(2)
  expect(row.all_coverage_percent).toBe(40)
  expect(row.coverage_percent).toBe(25)
  expect(changedStatistics(old, next).keys.has("all_covered")).toBe(true)
})

test("project folder and deduplication pass through with distinct exclusion paths", () => {
  expect(scopeFor("/Boot",true," /Boot/old\n/Boot/ref\r\n/Boot/old\n")).toEqual({
    tree:"/Boot", deduplicate:true, exclude:"/Boot/old\n/Boot/ref",
  })
})

test("API fixture renders and incomplete snapshots never replace valid data", () => {
  const response = { ...nativeSnapshot, completed_copies: null }
  expect(validSnapshot(response, response.project_id)).toBe(true)
  expect(validSnapshot(response, "other")).toBe(false)
  for (const key of ["snapshot_version", "observed_ms", "modules", "totals", "excluded", "unavailable"]) {
    expect(validSnapshot({ ...response, [key]: undefined }, response.project_id)).toBe(false)
  }
  expect(validSnapshot({ ...response, totals: { ...response.totals, covered: -1 } }, response.project_id)).toBe(false)
})

test("open programs are keyed by absolute path even when names match", () => {
  expect(programPaths([{name:"a",path:"/Boot/a"},{name:"a",path:"/Ref/a"},"a","b"]))
    .toEqual(["/Boot/a","/Ref/a","b"])
  expect(programPaths([{name:"same"},{name:"same"}])).toEqual([])
})

test("the native current path opens first without guessing an ambiguous name", () => {
  const boot = { name: "same", path: "/Boot/same" }
  const ref = { name: "same", path: "/Ref/same", is_current: true }
  expect(programPaths([boot, ref])).toEqual(["/Ref/same", "/Boot/same"])
  expect(programPaths([boot, ref, { name: "same", is_current: true }])).toEqual(["/Boot/same", "/Ref/same"])
  expect(programPaths([boot, { name: "same", is_current: true }])).toEqual(["/Boot/same"])
})

test("an unavailable program list preserves the workbench only for the same session", () => {
  const previous = { session: { session: "active", session_generation: "id" }, programs: ["/a"], files:{}, folder:"/" }
  const partial = { ...previous, programs:[], warnings:["programs_unavailable"] }
  expect(projectRefresh(previous, partial).programs).toEqual(["/a"])
  expect(projectRefresh(previous, {...partial, session:{session_generation:"new"}}).programs).toEqual([])
  expect(projectRefresh(previous, {...partial, warnings:[]}).programs).toEqual([])
  const listing = { ...previous, files: { folders: ["Boot"] } }
  const failed = { ...partial, warnings:["project_files_unavailable"] }
  expect(projectRefresh(listing, failed).files).toEqual(listing.files)
  expect(projectRefresh(listing, {...failed,folder:"/Boot"}).files).toEqual({})
  expect(projectRefresh(listing, {...failed,session:{session_generation:"new"}}).files).toEqual({})
  expect(projectRefresh(listing, {...partial,session:{session:"busy",session_generation:"id"}}).programs).toEqual(["/a"])
  expect(isOpenSession("busy")).toBe(true)
  expect(isOpenSession("available")).toBe(false)
})

test("patches replace only requested rows and use the native denominator and rounding", () => {
  const base = fixture(2), patch = { ...fixture(4), incremental: true, snapshot_version: "patch" }
  const other = { ...base.modules[0]!, file_id: "other", path: "/Boot/other" }
  base.modules.push(other)
  base.selected_programs = base.totals.programs = 2
  for (const key of Object.keys(other.counts) as (keyof typeof other.counts)[]) {
    if (!key.endsWith("percent")) base.totals[key]! *= 2
  }
  patch.modules[0]!.counts.eligible = 7
  const change = { path: "/Boot/main", observed_ms: 28, changes: [{ field: "hypothesis" as const, before: 2, after: 4 }] }
  base.recent_changes = [change, { ...change, path: other.path, observed_ms: 26 }]
  patch.recent_changes = [change]
  expect(validSnapshot({ ...patch, recent_changes: [{ ...change, path: "/wrong" }] }, "a")).toBe(false)
  const next = patchStatistics(base, patch, ["/Boot/main"])!
  expect(next.recent_changes).toEqual(base.recent_changes)
  expect(next.modules[1]).toBe(other)
  expect(next.totals.covered).toBe(6)
  expect(next.totals).toMatchObject({all_covered:6, special_covered:0, all_coverage_percent:30})
  expect(next.totals.eligible).toBe(15)
  expect(next.totals.coverage_percent).toBe(40)
  expect(next.totals.named_percent).toBe(80)
  expect(next.snapshot_version).toBe("v")
  expect(coverageDelta(base, next)).toBe(2)
  expect(changedStatistics(base, next).paths).toEqual(new Set(["/Boot/main"]))
  expect(changedStatistics(base, next).keys.has("remaining")).toBe(true)
  expect(changedStatistics(next, next).keys.size).toBe(0)
})

test("missing, duplicate, foreign or replaced files require full reconciliation", () => {
  const base = fixture(3)
  const patch = { ...fixture(2), incremental: true }
  expect(patchStatistics(base, patch, ["/Boot/other"])).toBeNull()
  expect(patchStatistics(base, patch, ["/Boot/main", "/Boot/main"])).toBeNull()
  expect(patchStatistics(base, { ...patch, project_id: "other" }, ["/Boot/main"])).toBeNull()
  expect(patchStatistics(base, { ...patch, incremental: false }, ["/Boot/main"])).toBeNull()
  patch.modules[0]!.file_id = "replacement"
  expect(patchStatistics(base, patch, ["/Boot/main"])).toBeNull()
})

test("scope uses directory boundaries and skips exclusions and unrelated invalidations", () => {
  const scope = scopeFor("/Boot", false, "/Boot/old")
  const data = { project_id: "a", paths: ["/Boot/old/x", "/Boot/older/y", "/Boot2/z"] }
  expect(affectedModules(data, "a", scope)).toEqual(["/Boot/older/y"])
  expect(affectedModules(data, "b", scope)).toBeNull()
  expect(affectedModules({ ...data, paths: [] }, "a", scope)).toBeNull()
  expect(affectedModules(data, "a", { ...scope, deduplicate: true })).toBe("full")
  expect(affectedModules({ full: true }, "a", scope)).toBe("full")
  expect(affectedModules({ ...data, paths: ["/Boot/a\nb"] }, "a", scope)).toBe("full")
})

test("coalescing has bounded memory, trailing delay and hard deadline under continuous activity", () => {
  const queue = new StatisticsQueue()
  expect(queue.delay(0)).toBeNull()
  queue.add(["/a"], 0)
  expect(queue.delay(0)).toBe(250)
  queue.add(["/a", "/b"], 200)
  expect(queue.delay(200)).toBe(250)
  queue.add(["/c"], 400)
  queue.add(["/c"], 600)
  expect(queue.delay(600)).toBe(200)
  queue.add(["/c"], 830)
  expect(queue.delay(830)).toBe(0)
  expect(queue.take()).toEqual(["/a", "/b", "/c"])
  expect(queue.delay(5400)).toBeNull()
  queue.add(Array.from({ length: 65 }, (_, i) => "/m" + i), 5400)
  expect(queue.take()).toBe("full")
  queue.add("full", 8000, true)
  queue.add(["/b"], 8001)
  expect(queue.delay(8001)).toBe(0)
  expect(queue.take()).toBe("full")
})
