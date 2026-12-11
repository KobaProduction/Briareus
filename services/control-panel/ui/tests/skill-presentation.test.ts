import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { skillCountForm, skillLabel, normalizeSkillSearch } from "../src/pages/services/knowledge/skills-manager/skill-presentation"

describe("Skills Manager human-friendly presentation", () => {
  test("displays readable names while retaining exact identifiers in the model", () => {
    expect(skillLabel("context-engineering")).toBe("Context Engineering")
    expect(skillLabel("ai-agent-workflow")).toBe("AI Agent Workflow")
    expect(skillLabel("scientific_literature")).toBe("Scientific Literature")
    expect(skillLabel("arthur-koba-devops")).toBe("Arthur Koba DevOps")
    expect(skillLabel("openipc-porting")).toBe("OpenIPC Porting")
    expect(normalizeSkillSearch("Context Engineering")).toBe(normalizeSkillSearch("context-engineering"))
  })
  test("uses grammatical plural categories, not numeric thresholds", () => {
    expect([0, 1, 2, 4, 5, 11, 21, 22, 25, 101].map(n => skillCountForm(n, "ru")))
      .toEqual(["many", "one", "few", "few", "many", "many", "one", "few", "many", "one"])
    expect([0, 1, 2].map(n => skillCountForm(n, "en"))).toEqual(["other", "one", "other"])
  })

})

describe("Skills Manager webhook URL presentation", () => {
  test("displays the owner-generated URL as output, not an editable field", () => {
    const panel = readFileSync(new URL("../src/pages/services/knowledge/skills-manager/SkillWebhookPanel.vue", import.meta.url), "utf8")
    expect(panel).toContain('<output v-if="webhookUrl"')
    expect(panel).toContain('@click="copy(webhookUrl!)"')
    expect(panel).not.toContain('input :value="webhookUrl"')
    expect(panel).not.toContain('v-model="webhookOrigin"')
  })
})
