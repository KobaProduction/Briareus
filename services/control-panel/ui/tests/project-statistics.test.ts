import { expect, test } from "bun:test"
import { moduleRows, coverageDelta, scopeFor, validSnapshot } from "../src/pages/services/analysis/ghidra/statistics"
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

test("an unavailable program list preserves the workbench only for the same session", () => {
  const previous = { session: { session: "active", session_generation: "id" }, programs: ["/a"], files:{}, folder:"/" }
  const partial = { ...previous, programs:[], warnings:["programs_unavailable"] }
  expect(projectRefresh(previous, partial).programs).toEqual(["/a"])
  expect(projectRefresh(previous, {...partial, session:{session_generation:"new"}}).programs).toEqual([])
  expect(projectRefresh(previous, {...partial, warnings:[]}).programs).toEqual([])
  expect(isOpenSession("busy")).toBe(true)
  expect(isOpenSession("available")).toBe(false)
})
