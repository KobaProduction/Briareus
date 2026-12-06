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
