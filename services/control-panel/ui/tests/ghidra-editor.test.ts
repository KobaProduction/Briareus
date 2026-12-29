import { test, expect } from "bun:test"
import { callDestination, codeLines, exactPath, resolvedCall } from "../src/pages/services/analysis/ghidra/browser-state"
import type { AnalysisCall } from "../src/shared/api/analysis"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"

const lib: AnalysisCall = {
  site: "ram:0800", kind: "external", program: "/Lib/Storage", library: "Storage",
  file_id: "storage-1", name: "Open", import_name: "Open", reason: "program_closed",
}
test("a mapped library opens only with an identity and resolves by site after opening", () => {
  expect(callDestination(lib, "/app")).toEqual({program:"/Lib/Storage", address:"",fileId:"storage-1"})
  for (const patch of [{ file_id:undefined }, { program:undefined }, { reason:"missing_export" }, { program:"../other" }]) {
    expect(callDestination({...lib, ...patch}, "/app")).toBeNull()
  }
  const found = {...lib, name:"OpenFile", reason:undefined, address:"ram:0100"}
  expect(resolvedCall([found],lib)).toEqual(found)
  expect(resolvedCall([found,found],lib)).toBeNull()
  for (const patch of [{file_id:"replacement"}, {site:"ram:0"}, {import_name:"OpenFile"}, {import_name:undefined}, {library:"different"}, {program:"/A/Storage"}]) {
    expect(resolvedCall([{...found,...patch}],lib)).toBeNull()
  }
})
test("never infer a target from the displayed name or a non-canonical path", () => {
  const local: AnalysisCall = {name:"Item",kind:"internal",site:"ram:10",address:"ram:20",file_id:"a"}
  expect(callDestination(local, "/app")).toEqual({ program:"/app", address:"ram:20", fileId:"a" })
  expect(callDestination({...local,kind:"indirect"}, "/app")).toBeNull()
  expect(callDestination({...local,address:undefined}, "/app")).toBeNull()
  for (const path of ["../abc","/a/../b","/a/./b","/a//b","/a\\b"]) expect(exactPath(path)).toBe(false)
})
test("source locations are UTF-16 ranges, not inferred matches in text or comments", () => {
  const source = '  /* 📁 */ Open(); // Open() <script>'
  const start = source.indexOf("Open")
  const span = {...lib, line:2, start, end:start + 4}
  const lines = codeLines("void init() {\r\n" + source + "\r\n}",[span])
  expect(lines[1].parts.map(p => p.text).join("")).toBe(source)
  expect(lines[1].parts.filter(p => p.call)).toEqual([{call:span,text:"Open"}])
  for (const calls of [[span,span], [{...span,start:-1}], [{...span,end:999}]]) {
    expect(codeLines("\n" + source,calls)[1].parts.filter(p => p.call)).toEqual([])
  }
})
test("editor locales are complete", () => {
  expect(Object.keys(en.ghEditor).sort()).toEqual(Object.keys(ru.ghEditor).sort())
})
