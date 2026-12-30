import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"
function component(path: string): string {
  const source = readFileSync(fileURLToPath(new URL("../src/pages/services/" + path, import.meta.url)), "utf8")
  expect(parse(source, { filename: path }).errors).toEqual([])
  return source
}
const terminal = component("infrastructure/server/ServerTerminalPage.vue")
const ghidra = component("analysis/ghidra/GhidraProjects.vue")
const ghidraSettings = component("analysis/ghidra/GhidraSettings.vue")
const ghidraWorkers = readFileSync(fileURLToPath(new URL("../src/pages/services/analysis/ghidra/project-restart.ts", import.meta.url)), "utf8")

describe("Terminal/Ghidra administration live locale and write states (#598)", () => {
  test("Ghidra exposes the project policy and distinguishes queued saves", () => {
    expect(Object.keys(en.ghPolicy).sort()).toEqual(Object.keys(ru.ghPolicy).sort())
    expect(ghidraSettings).toContain("setAnalysisPolicy(")
    expect(ghidraSettings).toContain('aria-describedby="gh-auto-help"')
    expect(ghidraSettings).toContain(':max="settings.worker_count"')
    expect(ghidraWorkers).toContain("confirmAction(")
    expect(ghidraWorkers).toContain("recoverAnalysisWorker(index, token,")
    expect(component("analysis/ghidra/GhidraProgramWorkbench.vue")).toContain("ghPolicy.queued")
  })

  test("terminal and Ghidra project table columns track locale changes", () => {
    for (const [source, names] of [[terminal, ["workspaceColumns", "jobColumns"]], [ghidra, ["projectColumns"]]] as const) {
      for (const name of names) {
        expect(source).toContain(`const ${name} = computed(() => [`)
        expect(source).not.toContain(`const ${name} = [`)
      }
    }
  })
  test("Terminal policy cannot be submitted twice, stale GET cannot overwrite write and error is announced", () => {
    expect(terminal).toContain("if (!settings.value || savingPolicy.value || !policyDirty.value) return")
    expect(terminal).toContain("const generation = policyGeneration")
    expect(terminal).toContain("generation === policyGeneration && !policyDirty.value && !savingPolicy.value")
    expect(terminal).toContain('v-if="policyError" role="alert"')
    expect(terminal).toContain(':disabled="savingPolicy"')
    expect(terminal).toContain('detailGeneration')
    expect(terminal).toContain('v-if="detailError" role="alert"')
  })
  test("Ghidra create failure stays in active dialog with draft, retries only after request settles", () => {
    expect(ghidra).toContain("if (creating.value || !projectName.value.trim()) return")
    expect(ghidra).toContain('v-if="createError" role="alert"')
    expect(ghidra).toContain(':open="createOpen"')
    expect(ghidra).toContain(':busy="creating"')
    expect(ghidra).toContain('@update:open="($event) => { if (!$event && !(creating)) closeCreate() }"')
    expect(ghidra).toContain('import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"')
    expect(ghidra).toContain('v-model="projectName"')
    expect(ghidra).toContain(':disabled="creating"')
    expect(ghidra).not.toContain('v-model:open="createOpen"')
    expect(ghidraSettings).toContain('v-if="error" role="alert"')
    expect(ghidraSettings).toContain('if (!settings.value || busy.value) return')
    expect(ghidraSettings).not.toContain("GhidraWorkers")
    expect(ghidraWorkers).toContain("current?.index !== index || current.token !== token")
    expect(ghidra).toContain('v-if="error" role="alert"')
  })
  test("both locales include all introduced fallback errors", () => {
    for (const key of ["loadFailed", "policySaveFailed", "jobInspectFailed"] as const) {
      expect(en.terminal[key]).toBeTruthy(); expect(ru.terminal[key]).toBeTruthy()
    }
    for (const key of ["loadFailed", "policySaveFailed", "createFailed", "inspectFailed"] as const) {
      expect(en.analysis[key]).toBeTruthy(); expect(ru.analysis[key]).toBeTruthy()
    }
    expect(Object.keys(en.terminal).sort()).toEqual(Object.keys(ru.terminal).sort())
    expect(Object.keys(en.analysis).sort()).toEqual(Object.keys(ru.analysis).sort())
  })
})
