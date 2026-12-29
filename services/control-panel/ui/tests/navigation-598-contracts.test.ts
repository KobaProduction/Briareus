import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import { serviceSectionPath } from "../src/shared/navigation/routes"

function sfc(path: string) {
  const full = fileURLToPath(new URL("../src/" + path, import.meta.url))
  const source = readFileSync(full, "utf8")
  const descriptor = parse(source, { filename: full })
  expect(descriptor.errors).toEqual([])
  return { source, script: descriptor.descriptor.scriptSetup?.content ?? "" }
}

describe("Control Panel route and preview contracts (#598)", () => {
  const tabRoutes = [
    ["pages/settings/SettingsPage.vue", "settings"],
    ["pages/services/ServicePageTabs.vue", "serviceSectionPath(props.hand, next)"],
  ] as const

  for (const [file, routePrefix] of tabRoutes) {
    test(file + " preserves a distinct browser history entry per selected section", () => {
      const { script } = sfc(file)
      expect(script).toContain("navigation.navigate(")
      expect(script).toContain(routePrefix)
      expect(script).not.toMatch(/navigation\.navigate\([^\n]*,\s*true\)/)
    })
  }

  for (const [hand, sections] of [
    ["ghidra", ["projects", "settings"]],
    ["analysis-g", ["projects", "settings"]],
    ["server", ["files", "terminal", "cache"]],
    ["github", ["accounts", "parameters"]],
    ["gitlab", ["accounts", "parameters"]],
    ["grafana", ["accounts"]],
  ] as const) {
    test(hand + " tabs have distinct routes under the service root", () => {
      for (const section of [...sections, "instructions"]) {
        expect(serviceSectionPath(hand, section)).toBe(`services/${hand}/${section}`)
      }
    })
  }

  test("preview never offers a working SSO switch or logout", () => {
    const { source, script } = sfc("app/App.vue")
    expect(script).toContain("if (runtimeConfig.preview) return")
    const guarded = source.split('<Tooltip v-if="!runtimeConfig.preview">').slice(1).map(block => block.split("</Tooltip>")[0])
    for (const action of ["app.switchAccount", "app.signOut"]) {
      expect(guarded.some(block => block.includes("t('" + action + "')") && block.includes("<TooltipTrigger"))).toBe(true)
    }
  })

  test("Analyzer-G and Analyzer-R use the same named generic provider page", () => {
    const { script } = sfc("app/App.vue")
    expect(script).toContain('providerPage ?? ServicesPage')
    expect(script).toContain("{ serviceId: id }")
    expect(script).not.toContain('AnalysisPage.vue')
    const { source } = sfc("pages/services/ServicesPage.vue")
    expect(source).toContain('service?.name ?? t(\'services.title\')')
    expect(source).toContain('<PageHeader')
    expect(source).toContain('@click="connect"')
  })
})
