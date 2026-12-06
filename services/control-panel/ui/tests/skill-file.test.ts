import { describe, expect, test } from "bun:test"
import { readCompleteSkillFile, validSkillPath, validSkillSlug } from "../src/shared/lib/skill-file"
import type { SkillReadChunk } from "../src/shared/api/skills"

const revision = "a".repeat(64)
const path = "references/guide.md"
async function digest(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  return Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), b => b.toString(16).padStart(2, "0")).join("")
}
async function fixture(bytes: Uint8Array<ArrayBuffer>, encoding: SkillReadChunk["encoding"]) {
  const sha256 = await digest(bytes)
  const file = { path, size: bytes.length, sha256 }
  const offsets: number[] = []
  async function read(offset: number, limit: number): Promise<SkillReadChunk> {
    offsets.push(offset)
    let end = Math.min(offset + limit, bytes.length)
    if (encoding === "utf8") {
      while (end < bytes.length && (bytes[end]! & 0xc0) === 0x80) end--
    }
    const part = bytes.slice(offset, end)
    return {
      path, revision, sha256, total_bytes: bytes.length, offset,
      next_offset: end === bytes.length ? null : end, encoding,
      data: encoding === "utf8"
        ? new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(part)
        : btoa(Array.from(part, b => String.fromCharCode(b)).join("")),
    }
  }
  return { file, read, offsets }
}
describe("verified Skills Manager file editor", () => {
  test("reconstructs UTF-8 bytes across boundary, preserving BOM and CRLF", async () => {
    const text = "\ufeff" + "a".repeat(16379) + "🔬\r\n" + "Кириллица 日本語\r\n".repeat(1200)
    const f = await fixture(new TextEncoder().encode(text), "utf8")
    const result = await readCompleteSkillFile(revision, f.file, f.read)
    expect(result).toEqual({ encoding: "utf8", text })
    expect(f.offsets[0]).toBe(0)
    expect(f.offsets[1]).toBeLessThan(16384)
    expect(f.offsets.length).toBeGreaterThan(2)
  })
  test("rejects premature completion, mixed revisions and modified bytes", async () => {
    const f = await fixture(new TextEncoder().encode("a".repeat(20000)), "utf8")
    await expect(readCompleteSkillFile(revision, f.file, async (offset, limit) => ({
      ...await f.read(offset, limit), next_offset: null,
    }))).rejects.toThrow("range")
    await expect(readCompleteSkillFile(revision, f.file, async (offset, limit) => ({
      ...await f.read(offset, limit), revision: "b".repeat(64),
    }))).rejects.toThrow("metadata")
    await expect(readCompleteSkillFile(revision, f.file, async (offset, limit) => {
      const chunk = await f.read(offset, limit)
      return { ...chunk, data: chunk.data.replace(/^a/, "b") }
    })).rejects.toThrow("integrity")
  })
  test("binary files retain exact bytes and empty text is valid", async () => {
    const bytes = Uint8Array.from({ length: 33000 }, (_, i) => i % 256)
    const f = await fixture(bytes, "base64")
    expect(await readCompleteSkillFile(revision, f.file, f.read)).toEqual({ encoding: "base64", bytes })
    const empty = await fixture(new Uint8Array(), "utf8")
    expect(await readCompleteSkillFile(revision, empty.file, empty.read)).toEqual({ encoding: "utf8", text: "" })
  })
  test("rejects unsafe paths and ambiguous skill identifiers", () => {
    for (const value of ["../private", "/absolute", "a//b", "a\\b", "a/.git/config", "界".repeat(200)]) expect(validSkillPath(value)).toBe(false)
    expect(validSkillPath("references/guide.md")).toBe(true)
    for (const value of ["", "A", "-skill", "a--b", "a/b"]) expect(validSkillSlug(value)).toBe(false)
    expect(validSkillSlug("science-1")).toBe(true)
  })
})
