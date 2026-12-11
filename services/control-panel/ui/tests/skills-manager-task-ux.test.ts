import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"

const component = (path: string) => readFileSync(new URL("../src/pages/services/knowledge/skills-manager/" + path, import.meta.url), "utf8")

describe("Skills Manager source-specific UX", () => {
  const page = component("SkillsManagerPage.vue")
  const permissions = component("SkillPermissionsPanel.vue")
  test("GitHub files are previews, not editable-looking text fields", () => {
    expect(page).toContain("v-if=\"m.source.source.kind === 'local' && localEditorOpen\"")
    expect(page).toContain("<pre class=\"max-h-96")
    expect(page).toContain("skills.openInGithub")
    expect(page).not.toContain(":readonly=\"m.source.source.kind === 'github'")
  })
  test("local editing requires an explicit action and supports cancellation", () => {
    expect(page).toContain("skills.editLocalFile")
    expect(page).toContain("localEditorOpen = true")
    expect(component("useSkillsManager.ts")).toContain("async function discardFileDraft()")
    expect(page).toContain("@click=\"closeLocalEditor\"")
  })
  test("new MCP clients do not falsely appear to have unsaved changes", () => {
    expect(permissions).toContain("!!selected.value &&")
    expect(permissions).toContain("draftUpdates = ref(false)")
    expect(permissions).toContain("skills.clientConnection")
    expect(permissions).toContain("skills.connectedAs")
    expect(permissions).toContain("skills.auditOtherOperation")
  })
  test("RU and EN distinguish Marketplace from MCP permissions", () => {
    for (const locale of [ru, en]) {
      expect(locale.skills.nativeMarketplaceTitle.length).toBeGreaterThan(10)
      expect(locale.skills.clientConnection).toContain("{number}")
      expect(locale.skills.connectedAs).toContain("{name}")
      expect(locale.skills.auditAction.update_source).toBeTruthy()
      expect(locale.skills.nativeSkillDocs).toBeTruthy()
    }
  })
})
