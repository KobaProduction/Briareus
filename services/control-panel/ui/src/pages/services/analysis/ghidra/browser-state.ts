import type { AnalysisCall } from "@/shared/api/analysis"

export interface Destination {
  program: string
  address: string
  fileId?: string
  line?: number
  left?: number
  top?: number
}

export function exactPath(path: string) {
  return path.startsWith("/") && !path.includes("\\") && path.slice(1).split("/").every(p => p && p !== "." && p !== "..")
}

export function callDestination(call: AnalysisCall, current: string): Destination | null {
  if (!call.file_id || call.kind === "indirect" || call.kind === "unresolved") return null
  const path = call.program || (call.kind === "external" ? "" : current)
  if (!path || (path !== current && !exactPath(path))) return null
  if (!call.address && (call.kind !== "external" || path === current || call.reason !== "program_closed")) return null
  return { program: path, address: call.address || "", fileId: call.file_id }
}

// Rescan only after an explicitly requested library open. Never jump by display name.
export function resolvedCall(calls: AnalysisCall[], previous: AnalysisCall) {
  if (previous.kind !== "external" || !previous.site || !previous.file_id || !previous.library
    || !previous.program || !exactPath(previous.program) || !previous.import_name) return null
  const match = calls.filter(next => next.kind === "external" && next.site === previous.site
    && next.file_id === previous.file_id && next.library === previous.library
    && next.program === previous.program && next.import_name === previous.import_name)
  return match.length === 1 && match[0].address ? match[0] : null
}

type Part = { text: string; tone?: string; call?: AnalysisCall }
const control = /^(?:if|else|switch|case|break|continue|for|while|do|return|goto|default|sizeof|NULL|true|false)$/
const types = /^(?:void|bool|char|byte|short|int|long|unsigned|float|double|const|struct|size_t|undefined\d*|u?int\d*(_t)?|EFI_\w+)$/
const pattern = /\/\/.*|\/\*[\s\S]*?(?:\*\/|$)|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[a-zA-Z_]\w*|\b(?:0x[\da-fA-F]+|\d+)\b/g
function tokens(text: string, parts: Part[]) {
  let prev = 0
  for (const match of text.matchAll(pattern)) {
    const word = match[0]
    const tone = control.test(word) ? "flow" : types.test(word) ? "type" : /^\d/.test(word) ? "num"
      : /^["']/.test(word) ? "str" : word.startsWith("/") ? "note" : ""
    if (!tone) continue
    if (match.index > prev) parts.push({ text: text.slice(prev, match.index) })
    parts.push({ text: word, tone })
    prev = match.index + word.length
  }
  if (prev < text.length) parts.push({ text: text.slice(prev) })
}

export function codeLines(code: string, calls: AnalysisCall[]) {
  const locations = new Map<number, AnalysisCall[]>()
  for (const call of calls) {
    if (!call.line) continue
    const list = locations.get(call.line) ?? []
    list.push(call)
    locations.set(call.line, list)
  }
  return code.split(/\r?\n/).map((text, index) => {
    const parts: Part[] = []
    let pos = 0
    const targets = locations.get(index + 1) ?? []
    for (const call of targets.sort((a, b) => (a.start ?? 0) - (b.start ?? 0))) {
      const { start, end } = call
      if (start == null || end == null || !Number.isInteger(start) || !Number.isInteger(end)
        || start < pos || end <= start || end > text.length) continue
      tokens(text.slice(pos, start), parts)
      const sameSpan = targets.filter(other => other.start === start && other.end === end)
      const value = text.slice(start, end)
      parts.push(sameSpan.length === 1 ? { text: value, call } : { text: value })
      pos = end
    }
    tokens(text.slice(pos), parts)
    return { parts, text }
  })
}

export function message(caught: unknown) {
  return caught instanceof Error ? caught.message : String(caught)
}
