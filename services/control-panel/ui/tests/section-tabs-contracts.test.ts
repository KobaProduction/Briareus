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
    ["pages/services/ServicePageTabs.vue", ["GuidancePanel", "slot"]],
    ["pages/services/web/playwright/PlaywrightPage.vue", ["BrowserOperator", "ManagedSessions"]],
    ["pages/settings/SettingsPage.vue", ["InterfaceSettingsPanel", "TelemetryPanel"]],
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

  test("the selected service renders in the shared tabs unless editing instructions", () => {
    const wrappers = find(vue("app/App.vue").template, "ServicePageTabs")
    expect(wrappers).toHaveLength(1)
    expect(find(wrappers[0], "component")).toHaveLength(1)
    const { source } = vue("pages/services/ServicePageTabs.vue")
    expect(source).toContain("catalog.service(props.hand)?.guidance_available !== true")
    expect(source).toContain(`v-if="section === 'instructions'"`)
    expect(source).toContain("<slot v-else")
  })

  const routedPanels: Array<[string, string[]]> = [
    ["pages/services/infrastructure/server/ServerPage.vue", ["FilesPage", "TerminalPage", "CachePage"]],
    ["pages/services/analysis/ghidra/GhidraPage.vue", ["GhidraProjects", "GhidraSettings"]],
    ["widgets/provider-configuration/ProviderConfiguration.vue", ["AccountsPanel", "VcsPolicyPanel", "GrafanaPolicyPanel", "SignozPolicyPanel"]],
  ]
  for (const [path, tags] of routedPanels) {
    test(path + " supplies routed content without duplicating the service tabs", () => {
      const { template } = vue(path)
      expect(find(template, "SectionTabs")).toHaveLength(0)
      for (const tag of tags) expect(find(template, tag)).toHaveLength(1)
    })
  }

  test("Skills Manager intentionally uses one direct catalog screen", () => {
    const { source, template } = vue("pages/services/knowledge/skills-manager/SkillsManagerPage.vue")
    expect(find(template, "SectionTabs")).toHaveLength(0)
    expect(find(template, "Select")).toHaveLength(1)
    expect(source).not.toContain("SkillPermissionsPanel")
  })
})
