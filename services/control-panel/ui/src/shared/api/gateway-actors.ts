/** Trusted, minimal display projection. Never render arbitrary identity claims. */
export type CallActor = { kind: "oidc_account"; label: string; login?: string | null }
export interface NodeCallActors {
  version: 1
  node: string
  records: Array<{ id: number; actor: CallActor | null }>
}
export function validActor(value: unknown): value is CallActor {
  if (!value || typeof value !== "object" || !("kind" in value) || !("label" in value)) return false
  return value.kind === "oidc_account" && typeof value.label === "string" && /^account-[a-f0-9]{32}$/.test(value.label)
    && (!("login" in value) || value.login == null || (typeof value.login === "string" && value.login.length > 0 && value.login.length <= 128 && !/[\\x00-\\x1f\\x7f]/.test(value.login)))
}
export function validActors(value: unknown, ids: number[]): value is NodeCallActors {
  if (!value || typeof value !== "object" || !("version" in value) || value.version !== 1) return false
  if (!("node" in value) || typeof value.node !== "string" || !value.node || value.node.length > 800) return false
  if (!("records" in value) || !Array.isArray(value.records) || value.records.length !== ids.length) return false
  return new Set(ids).size === ids.length && value.records.every((row, i) => row && typeof row === "object"
    && row.id === ids[i] && (row.actor === null || validActor(row.actor)))
}
