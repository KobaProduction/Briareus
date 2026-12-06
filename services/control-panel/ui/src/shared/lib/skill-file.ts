import type { SkillFileInfo, SkillReadChunk } from "@/shared/api/skills"

export const MAX_SKILL_FILE_BYTES = 2 * 1024 * 1024
const CHUNK = 16 * 1024

export type CompleteSkillFile = { encoding: "utf8"; text: string } | { encoding: "base64"; bytes: Uint8Array }

/** Never expose an incomplete, mixed-revision or corrupted document to the editor. */
export async function readCompleteSkillFile(
  revision: string,
  file: SkillFileInfo,
  read: (offset: number, limit: number) => Promise<SkillReadChunk>,
): Promise<CompleteSkillFile> {
  const validDigest = /^[a-f0-9]{64}$/
  if (!validDigest.test(revision) || !validDigest.test(file.sha256)
    || !Number.isSafeInteger(file.size) || file.size < 0 || file.size > MAX_SKILL_FILE_BYTES) {
    throw new Error("Invalid skill file metadata")
  }
  const bytes = new Uint8Array(file.size)
  let offset = 0
  let encoding: SkillReadChunk["encoding"] | null = null
  for (let count = 0; count <= Math.ceil(file.size / (CHUNK - 3)); count++) {
    const chunk = await read(offset, CHUNK)
    if (chunk.revision !== revision || chunk.path !== file.path || chunk.sha256 !== file.sha256
      || chunk.total_bytes !== file.size || chunk.offset !== offset
      || !["utf8", "base64"].includes(chunk.encoding)
      || (encoding !== null && encoding !== chunk.encoding)) {
      throw new Error("Skill file revision or chunk metadata changed")
    }
    encoding = chunk.encoding
    const part = encoding === "utf8"
      ? new TextEncoder().encode(chunk.data)
      : Uint8Array.from(atob(chunk.data), c => c.charCodeAt(0))
    const end = offset + part.length
    if (part.length > CHUNK || end > bytes.length
      || (chunk.next_offset === null ? end !== bytes.length
        : chunk.next_offset !== end || end >= bytes.length || part.length < CHUNK - 3)) {
      throw new Error("Incomplete or invalid skill file range")
    }
    bytes.set(part, offset)
    if (chunk.next_offset === null) {
      const digest = Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), b => b.toString(16).padStart(2, "0")).join("")
      if (digest !== file.sha256) throw new Error("Skill file integrity check failed")
      return encoding === "utf8"
        ? { encoding, text: new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes) }
        : { encoding, bytes }
    }
    offset = chunk.next_offset
  }
  throw new Error("Incomplete skill file")
}

export function validSkillSlug(value: string): boolean {
  return value.length <= 64 && /^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(value)
}
export function validSkillPath(value: string): boolean {
  return value.length > 0 && new TextEncoder().encode(value).length <= 512 && !value.includes("\\")
    && !/[\x00-\x1f\x7f-\x9f]/.test(value)
    && value.split("/").every(p => p !== "" && p !== "." && p !== ".." && p.toLowerCase() !== ".git")
}
