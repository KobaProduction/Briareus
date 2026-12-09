import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"

type TemplateNode = { tag?: string; children?: TemplateNode[]; props?: Array<{ name?: string; arg?: { content?: string } }> }

function vue(relativePath: string): { source: string; template: TemplateNode } {
  const source = readFileSync(fileURLToPath(new URL("../src/" + relativePath, import.meta.url)), "utf8")
  const parsed = parse(source)
  expect(parsed.errors).toEqual([])
  expect(parsed.descriptor.template).toBeTruthy()
  return { source, template: parsed.descriptor.template!.ast as TemplateNode }
}

function find(node: TemplateNode | undefined, tag: string): TemplateNode[] {
  if (!node) return []
  return [...(node.tag === tag ? [node] : []), ...(node.children ?? []).flatMap(child => find(child, tag))]
}

describe("shared SectionTabs native Reka semantics (#598)", () => {
  test("one controlled Reka Tabs list with a linked, lifecycle-preserving panel", () => {
    const { source, template } = vue("shared/ui/SectionTabs.vue")
    expect(source).toContain('from "reka-ui"')
    expect(find(template, "TabsRoot")).toHaveLength(1)
    expect(find(template, "TabsList")).toHaveLength(1)
    expect(find(template, "TabsTrigger")).toHaveLength(1)
    expect(find(template, "TabsContent")).toHaveLength(1)
    expect(find(find(template, "TabsContent")[0], "slot")).toHaveLength(1)
    expect(source).toContain(':model-value="modelValue"')
    expect(source).toContain(':value="modelValue"')
    expect(source).toContain('items.length > 1')
    expect(source).toContain(':aria-label="label"')
    expect(source).not.toContain("aria-pressed")
    expect(source).not.toContain("<button")
  })

  const consumers: Array<[string, string[]]> = [
    ["pages/services/infrastructure/server/ServerPage.vue", ["FilesPage", "TerminalPage", "CachePage"]],
    ["pages/services/analysis/ghidra/GhidraPage.vue", ["GhidraProjects", "GhidraWorkers"]],
    ["pages/services/web/playwright/PlaywrightPage.vue", ["BrowserOperator", "ManagedSessions"]],
    ["pages/settings/SettingsPage.vue", ["InterfaceSettingsPanel", "TelemetryPanel", "McpCallsSettingsPanel"]],
    ["widgets/provider-configuration/ProviderConfiguration.vue", ["AccountsPanel", "VcsPolicyPanel", "GrafanaPolicyPanel", "SignozPolicyPanel"]],
    ["pages/services/knowledge/skills-manager/SkillsManagerPage.vue", ["SkillPermissionsPanel"]],
  ]
  for (const [path, contentTags] of consumers) {
    test(path + " provides the active panel inside SectionTabs", () => {
      const { template } = vue(path)
      const roots = find(template, "SectionTabs")
      expect(roots).toHaveLength(1)
      const root = roots[0]!
      expect((root.props ?? []).some(p => p.name === "label" || p.arg?.content === "label")).toBe(true)
      for (const tag of contentTags) expect(find(root, tag)).toHaveLength(1)
    })
  }

  test("Skills Manager permission editor keeps its visited/v-show lifecycle", () => {
    const { source, template } = vue("pages/services/knowledge/skills-manager/SkillsManagerPage.vue")
    expect(source).toContain('const permissionsVisited = ref(false)')
    expect(source).toContain('watch(section, value => { if (value === "permissions") permissionsVisited.value = true })')
    const permissions = find(find(template, "SectionTabs")[0], "SkillPermissionsPanel")[0]
    expect(permissions).toBeTruthy()
    expect((permissions!.props ?? []).some(prop => prop.name === "show")).toBe(true)
  })
})
