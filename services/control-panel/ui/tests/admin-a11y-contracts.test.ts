import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import ru from "../src/shared/i18n/locales/ru"
import en from "../src/shared/i18n/locales/en"

type Node = {
  tag?: string
  props?: Array<{
    name?: string
    arg?: { content?: string }
    exp?: { content?: string }
    value?: { content?: string }
  }>
  children?: Node[]
}

function template(relative: string): string {
  const path = fileURLToPath(new URL("../src/" + relative, import.meta.url))
  const source = readFileSync(path, "utf8")
  const parsed = parse(source)
  expect(parsed.errors).toEqual([])
  expect(parsed.descriptor.template).toBeTruthy()
  return parsed.descriptor.template!.content
}

function elements(source: string, tag: string): Node[] {
  const ast = parse("<template>" + source + "</template>").descriptor.template?.ast as Node | undefined
  const matches: Node[] = []
  function visit(node: Node | undefined): void {
    if (!node) return
    if (node.tag === tag) matches.push(node)
    for (const child of node.children ?? []) visit(child)
  }
  visit(ast)
  return matches
}

function attribute(node: Node, name: string): boolean {
  return (node.props ?? []).some(p => p.name === name || p.arg?.content === name)
}

function boundValue(node: Node, name: string): string | undefined {
  return (node.props ?? []).find(p => p.arg?.content === name)?.exp?.content
}

describe("shared admin accessibility contract (#598)", () => {
  test("MCP Calls has no retired Panel archive or filters", () => {
    const source = template("pages/calls/CallsPage.vue")
    expect(elements(source, "Select")).toHaveLength(0)
    expect(elements(source, "GatewayCallsPanel")).toHaveLength(1)
    expect(source).not.toContain("archiveTab")
    expect(source).not.toContain("clearAll")
    expect(ru.calls.gatewayTitle).toBeTruthy()
    expect(en.calls.gatewayTitle).toBeTruthy()
  })

  test("browser address and browser-theme selector have accessible labels", () => {
    const source = template("pages/services/web/playwright/BrowserOperator.vue")
    const theme = elements(source, "SelectTrigger").find(node => node.props?.some(p => p.name === "id" && p.value?.content === "browser-theme-select"))
    expect(theme).toBeTruthy()
    expect(boundValue(theme!, "aria-label")).toBe("t('browser.browserTheme')")
    expect((theme!.props ?? []).find(p => p.name === "id")?.value?.content).toBe("browser-theme-select")
    expect(elements(source, "label").some(label => (label.props ?? []).some(p => p.name === "for" && p.value?.content === "browser-theme-select"))).toBe(true)
    const input = elements(source, "input").find(node =>
      (node.props ?? []).some(prop => prop.name === "model" && prop.exp?.content === "addressDraft"))
    expect(input).toBeTruthy()
    expect(boundValue(input!, "aria-label")).toBe("t('browser.addressBar')")
    expect(ru.browser.addressBar).toBeTruthy()
    expect(en.browser.addressBar).toBeTruthy()
  })

  test("Ghidra worker actions are scoped to the current project", () => {
    const source = template("pages/services/analysis/ghidra/ProjectActions.vue")
    const trigger = elements(source, "Button")[0]!
    expect(boundValue(trigger, "aria-label")).toContain("ghPolicy.more")
    expect(boundValue(trigger, "disabled")).toBe("disabled")
    const restart = elements(source, "DropdownMenuItem").find(item => boundValue(item, "disabled")?.includes("recoverable"))
    expect(boundValue(restart!, "disabled")).toBe("!recoverable || disabled")
    const settings = template("pages/services/analysis/ghidra/GhidraSettings.vue")
    expect(elements(settings, "ProjectActions")).toHaveLength(0)
    expect(elements(template("pages/services/analysis/ghidra/GhidraProjects.vue"), "ProjectActions")).toHaveLength(2)
  })

  test("native file picker announces the action, without changing upload API", () => {
    const source = template("pages/services/infrastructure/server/ServerFilesPage.vue")
    const picker = elements(source, "input").find(node =>
      (node.props ?? []).some(prop => prop.name === "type" && prop.value?.content === "file"))
    expect(picker).toBeTruthy()
    expect(boundValue(picker!, "aria-label")).toBe("t('files.uploadTitle')")
    expect(source).toContain('@change="selectUpload"')
  })

  test("toast announcements are live and its icon-only dismiss action is labelled", () => {
    const source = template("shared/notifications/ToastHost.vue")
    const article = elements(source, "article")[0]
    expect(article).toBeTruthy()
    expect(attribute(article!, "role")).toBe(true)
    expect(attribute(article!, "aria-live")).toBe(true)
    expect(attribute(article!, "aria-atomic")).toBe(true)
    expect(boundValue(article!, "role")).toContain("alert")
    expect(boundValue(article!, "aria-live")).toContain("assertive")
    const close = elements(source, "Button").find(node =>
      (node.props ?? []).some(p => p.arg?.content === "click"))
    expect(close).toBeTruthy()
    expect(attribute(close!, "aria-label")).toBe(true)
    expect(source).toContain("notifications.remove(item.id)")
    expect(source).toContain("t('common.close')")
    expect(ru.common.close).toBeTruthy()
    expect(en.common.close).toBeTruthy()
  })
})
