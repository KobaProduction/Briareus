import { describe, expect, test } from "bun:test"
import type { SourceInfo } from "../src/shared/api/skills"
import { skillLabel, normalizeSkillSearch, upstreamStatus, versionKind, versionPosition } from "../src/pages/services/knowledge/skills-manager/skill-presentation"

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
    expect(normalizeSkillSearch("Context Engineering")).toBe(normalizeSkillSearch("context-engineering"))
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
