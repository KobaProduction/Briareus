import { describe, expect, test } from "bun:test"
import { planSkillExport, readSkillArchive } from "../src/shared/lib/skill-archive"
import type { SkillSummary, SourceInfo } from "../src/shared/api/skills"

const revision = "a".repeat(64)
const source: SourceInfo = {
  source: { id: "workflow", kind: "local", repository: "", marketplace_root: "" },
  generation: 3, active: revision,
  settings: { enabled: true, disabled_packages: ["disabled"], disabled_skills: ["example/off"],
    public_skills: ["example/public"], mandatory: [] },
  revisions: [{ digest: revision, approved: true, commit: null, parent_revision: null, packages: 2, skills: 4 }],
}
const skills: SkillSummary[] = [
  ["example", "public"], ["example", "private"], ["example", "off"], ["disabled", "hidden"],
].map(([pkg, name]) => ({
  source: "workflow", package: pkg!, name: name!, package_version: "1.0.0",
  description: "Fixture", revision, commit: null, parent_revision: null, public: name === "public",
}))

describe("Skills Manager native export", () => {
  test("selects only the active enabled scope and requires explicit private consent", () => {
    const plan = planSkillExport(source, revision, skills, { kind: "marketplace" })!
    expect(plan.count).toBe(2)
    expect(plan.privateCount).toBe(1)
    expect(plan.request.allow_private).toBe(false)
    expect(plan.filename).toBe("workflow-marketplace-aaaaaaaaaaaa.zip")
    expect(planSkillExport(source, revision, skills, { kind: "skill", package: "example", name: "public" })?.privateCount).toBe(0)
    expect(planSkillExport(source, revision, skills, { kind: "package", package: "disabled" })).toBeNull()
    expect(planSkillExport(source, revision, skills, { kind: "skill", package: "example", name: "off" })).toBeNull()
  })
  test("rejects unapproved, mixed, disabled and invalid export targets", () => {
    expect(planSkillExport(source, "b".repeat(64), skills, { kind: "marketplace" })).toBeNull()
    expect(planSkillExport({ ...source, revisions: source.revisions.map(r => ({ ...r, approved: false })) }, revision, skills, { kind: "marketplace" })).toBeNull()
    expect(planSkillExport({ ...source, settings: { ...source.settings, enabled: false } }, revision, skills, { kind: "marketplace" })).toBeNull()
    expect(planSkillExport(source, revision, [...skills, { ...skills[0]!, revision: "b".repeat(64) }], { kind: "marketplace" })).toBeNull()
    expect(planSkillExport(source, revision, skills, { kind: "package", package: "../escape" })).toBeNull()
  })
  test("only accepts bounded ZIP bytes and rejects canceled or partial responses", async () => {
    const bytes = new Uint8Array([0x50, 0x4b, 3, 4, 7, 8])
    const signal = new AbortController().signal
    const response = (data: Uint8Array<ArrayBuffer>, headers: Record<string, string>) => new Response(data, { headers })
    const good = await readSkillArchive(response(bytes, { "content-type": "application/zip", "content-length": "6" }), signal)
    expect(new Uint8Array(await good.arrayBuffer())).toEqual(bytes)
    await expect(readSkillArchive(response(bytes, { "content-type": "application/json" }), signal)).rejects.toThrow("Invalid")
    await expect(readSkillArchive(response(bytes, { "content-type": "application/zip", "content-length": "7" }), signal)).rejects.toThrow("Incomplete")
    await expect(readSkillArchive(response(bytes, { "content-type": "application/zip", "content-length": "33554433" }), signal)).rejects.toThrow("Invalid")
    await expect(readSkillArchive(response(new Uint8Array([0, 0, 0, 0]), { "content-type": "application/zip" }), signal)).rejects.toThrow("signature")
    const canceled = new AbortController(); canceled.abort()
    await expect(readSkillArchive(response(bytes, { "content-type": "application/zip" }), canceled.signal)).rejects.toThrow()
  })
})
