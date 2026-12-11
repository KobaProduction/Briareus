import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"

const component = (path: string) => readFileSync(new URL("../src/pages/services/knowledge/skills-manager/" + path, import.meta.url), "utf8")

describe("Skills Manager focused GitHub catalog", () => {
  const page = component("SkillsManagerPage.vue")
  const model = component("useSkillsManager.ts")
  test("packages and skill toggles preserve exact owner identifiers", () => {
    expect(page).toContain("m.toggle({ kind: 'source' }, enabled)")
    expect(page).toContain("m.toggle({ kind: 'package', package: group.name }, enabled)")
    expect(page).toContain("m.toggle({ kind: 'skill', package: item.package, name: item.name }, enabled)")
    expect(model).toContain("skillsApi.visibility(current, target, enabled)")
  })
  test("GitHub is the exclusive authoring location; no local editor or plugin installer", () => {
    expect(page).toContain("m.importGithub()")
    expect(page).toContain("m.sync()")
    expect(page).toContain("skills.openInGithub")
    for (const retired of ["textarea", "SkillPermissionsPanel", "SkillPackagePreview", "SectionTabs", "nativeMarketplaceTitle", "skills.policies", "localEditorOpen", "m.saveFile", "m.exportArchive"]) {
      expect(page).not.toContain(retired)
    }
  })
  test("source selection uses managed Reka/select rather than a hardcoded native select", () => {
    expect(page).toContain("<AppSelect")
    expect(page).toContain("sourceOptions")
    expect(page).not.toContain("<select ")
    const select = readFileSync(new URL("../src/shared/ui/AppSelect.vue", import.meta.url), "utf8")
    expect(select).toContain("SelectRoot")
    expect(select).toContain("SelectItem")
    expect(select).toContain("SelectTrigger")
  })
  test("RU/EN cover import, visibility, synchronization, read-only MCP", () => {
    for (const locale of [ru, en]) {
      expect(locale.skills.connectGithubLibrary).toBeTruthy()
      expect(locale.skills.connectAndImport).toBeTruthy()
      expect(locale.skills.inventoryActive).toContain("{count}")
      expect(locale.skills.inventoryActive).toContain("{total}")
      expect(locale.skills.agentReadOnly).toBeTruthy()
      expect(locale.skills.githubSyncSettings).toBeTruthy()
    }
  })
})

describe("GitHub reconciliation fallback", () => {
  const page = component("SkillsManagerPage.vue")
  const settings = component("SkillPollingPanel.vue")
  test("configures a durable server-side GitHub check independent of webhook secrets", () => {
    expect(page).toContain("<SkillPollingPanel")
    expect(page).toContain("<SkillWebhookPanel")
    expect(settings).toContain("skillsApi.configurePolling")
    expect(settings).toContain('type="number"')
    expect(settings).not.toContain("secret")
    for (const locale of [ru, en]) {
      expect(locale.skills.pollInterval).toBeTruthy()
      expect(locale.skills.pollHint).toContain("60")
    }
  })
})
