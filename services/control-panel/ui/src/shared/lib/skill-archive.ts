import type { ExportRequest, ExportTarget, SkillSummary, SourceInfo } from "@/shared/api/skills"
import { validSkillSlug } from "./skill-file"

const MAX_EXPORT_BYTES = 32 * 1024 * 1024
const DIGEST = /^[a-f0-9]{64}$/

export interface SkillExportPlan {
  source: string
  request: ExportRequest
  filename: string
  count: number
  privateCount: number
}

/** The Hand independently validates the same authoritative generation and target. */
export function planSkillExport(source: SourceInfo, revision: string, skills: readonly SkillSummary[], target: ExportTarget): SkillExportPlan | null {
  const approved = source.revisions.find(r => r.digest === revision && r.approved)
  if (!validSkillSlug(source.source.id) || !DIGEST.test(revision) || source.active !== revision
    || !source.settings.enabled || !approved || approved.skills !== skills.length
    || new Set(skills.map(s => s.package + "/" + s.name)).size !== skills.length
    || !Number.isSafeInteger(source.generation) || source.generation < 0
    || skills.some(s => s.source !== source.source.id || s.revision !== revision
      || !validSkillSlug(s.package) || !validSkillSlug(s.name))) return null
  if (target.kind !== "marketplace" && !validSkillSlug(target.package)) return null
  if (target.kind === "skill" && !validSkillSlug(target.name)) return null
  const enabled = skills.filter(s => !source.settings.disabled_packages.includes(s.package)
    && !source.settings.disabled_skills.includes(s.package + "/" + s.name))
  const selected = enabled.filter(s => target.kind === "marketplace"
    || (s.package === target.package && (target.kind === "package" || s.name === target.name)))
  if (!selected.length || new Set(selected.map(s => s.package + "/" + s.name)).size !== selected.length) return null
  const privateCount = selected.filter(s => !source.settings.public_skills.includes(s.package + "/" + s.name)).length
  const suffix = target.kind === "marketplace" ? "marketplace" : target.kind === "package" ? target.package : target.package + "-" + target.name
  return {
    source: source.source.id,
    request: { generation: source.generation, revision, target: { ...target }, allow_private: false },
    filename: source.source.id + "-" + suffix + "-" + revision.slice(0, 12) + ".zip",
    count: selected.length,
    privateCount,
  }
}

/** Accept only bounded binary archive responses; never download an error page. */
export async function readSkillArchive(response: Response, signal: AbortSignal): Promise<Blob> {
  const sizeHeader = response.headers.get("content-length")
  const expectedSize = sizeHeader === null ? null : Number(sizeHeader)
  if (response.headers.get("content-type") !== "application/zip" || !response.body
    || (expectedSize !== null && (!Number.isSafeInteger(expectedSize) || expectedSize < 4 || expectedSize > MAX_EXPORT_BYTES))) {
    await response.body?.cancel()
    throw new Error("Invalid skill archive response")
  }
  const reader = response.body.getReader()
  const parts: Uint8Array<ArrayBuffer>[] = []
  let size = 0
  try {
    while (true) {
      signal.throwIfAborted()
      const { done, value } = await reader.read()
      if (done) break
      size += value.byteLength
      if (size > MAX_EXPORT_BYTES) throw new Error("Skill archive exceeds the download limit")
      parts.push(new Uint8Array(value))
    }
    signal.throwIfAborted()
    if (expectedSize !== null && size !== expectedSize && !response.headers.get("content-encoding")) {
      throw new Error("Incomplete skill archive response")
    }
    const blob = new Blob(parts, { type: "application/zip" })
    const prefix = new Uint8Array(await blob.slice(0, 4).arrayBuffer())
    if (prefix.length !== 4 || prefix[0] !== 0x50 || prefix[1] !== 0x4b || prefix[2] !== 3 || prefix[3] !== 4) {
      throw new Error("Invalid ZIP signature")
    }
    signal.throwIfAborted()
    return blob
  } catch (error) {
    await reader.cancel().catch(() => undefined)
    throw error
  } finally { reader.releaseLock() }
}

export function saveSkillArchive(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob)
  const link = document.createElement("a")
  link.href = url
  link.download = filename
  document.body.appendChild(link)
  try { link.click() } finally {
    link.remove()
    // Allow the browser to resolve the download before releasing the URL.
    window.setTimeout(() => URL.revokeObjectURL(url), 1000)
  }
}
