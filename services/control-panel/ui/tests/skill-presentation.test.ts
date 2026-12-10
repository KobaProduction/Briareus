import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SourceInfo } from "../src/shared/api/skills"
import { skillCountForm, skillLabel, normalizeSkillSearch, upstreamStatus, versionKind, versionPosition } from "../src/pages/services/knowledge/skills-manager/skill-presentation"

const active = "a".repeat(64)
const draft = "b".repeat(64)
const approved = "c".repeat(64)
const source = (): SourceInfo => ({
  source: { id: "ai-agent-workflow", kind: "github", repository: "example/workflows", marketplace_root: "" },
  generation: 1,
  active,
  settings: { enabled: true, disabled_packages: [], disabled_skills: [], public_skills: [], mandatory: [] },
  revisions: [
    { digest: active, commit: "1".repeat(40), parent_revision: null, approved: true, packages: 6, skills: 28 },
    { digest: draft, commit: "2".repeat(40), parent_revision: null, approved: false, packages: 6, skills: 28 },
    { digest: approved, commit: "1".repeat(40), parent_revision: active, approved: true, packages: 6, skills: 28 },
  ],
})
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
  test("revision statuses never infer chronology or expose digest by default", () => {
    const s = source()
    expect(s.revisions.map(revision => versionKind(s, revision))).toEqual(["active", "draft", "approved"])
    expect(s.revisions.map(revision => versionPosition(s, revision))).toEqual([null, null, null])
    s.revisions.push({ ...s.revisions[1]!, digest: "d".repeat(64) })
    expect(versionPosition(s, s.revisions[1]!)).toBe(1)
    expect(versionPosition(s, s.revisions[3]!)).toBe(2)
  })
  test("upstream comparison distinguishes already imported candidates", () => {
    const s = source()
    expect(upstreamStatus(s, "1".repeat(40))).toBe("current")
    expect(upstreamStatus(s, "2".repeat(40))).toBe("ready")
    expect(upstreamStatus(s, "3".repeat(40))).toBe("available")
    // A locally edited revision can retain the upstream commit; it is not a
    // clean imported candidate for an unrelated active version.
    s.revisions[1]!.parent_revision = active
    expect(upstreamStatus(s, "2".repeat(40))).toBe("available")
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
