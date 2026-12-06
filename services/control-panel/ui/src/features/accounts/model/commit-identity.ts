import type { CommitIdentity } from "@/shared/api/settings"

export function normalizedCommitIdentity(value: CommitIdentity): CommitIdentity {
  return { name: value.name.trim(), email: value.email.trim() }
}

export function validCommitIdentity(value: CommitIdentity): boolean {
  const { name, email } = normalizedCommitIdentity(value)
  if (!name && !email) return true
  const bytes = new TextEncoder()
  const unsafe = /[\p{Cc}<>]/u
  return Boolean(name && email && bytes.encode(name).length <= 256 && bytes.encode(email).length <= 320
    && !unsafe.test(name) && !unsafe.test(email) && /^[^\s@]+@[^\s@]+$/u.test(email))
}

/** Provider metadata is a display hint, not a stored override. */
export function readDefaultCommitIdentity(value: unknown): CommitIdentity | null {
  if (!value || typeof value !== "object") return null
  const pair = value as Partial<CommitIdentity>
  if (typeof pair.name !== "string" || typeof pair.email !== "string") return null
  const normalized = normalizedCommitIdentity({ name: pair.name, email: pair.email })
  return normalized.name && normalized.email && validCommitIdentity(normalized) ? normalized : null
}
