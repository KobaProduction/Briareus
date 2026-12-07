import type { GrantScope, SkillGrant, SkillPermission } from "@/shared/api/skills"
import { validSkillSlug } from "./skill-file"

export const skillPermissions: readonly SkillPermission[] = [
  "review", "edit", "import", "activate", "configure", "policy", "delete", "export",
]
export const globalSkillScope = (): GrantScope => ({ source: null, package: null, skill: null })
export function validGrantScope(scope: GrantScope): boolean {
  return !(scope.package !== null && scope.source === null || scope.skill !== null && scope.package === null)
    && [scope.source, scope.package, scope.skill].every(s => s === null || validSkillSlug(s))
}
export function grantAllowedAt(permission: SkillPermission, scope: GrantScope): boolean {
  return validGrantScope(scope) && (!(permission === "activate" || permission === "import") || scope.package === null)
}
export function sameGrantScope(a: GrantScope, b: GrantScope): boolean {
  return a.source === b.source && a.package === b.package && a.skill === b.skill
}
export function scopeCovers(a: GrantScope, b: GrantScope): boolean {
  return validGrantScope(a) && validGrantScope(b)
    && (a.source === null || a.source === b.source)
    && (a.package === null || a.package === b.package)
    && (a.skill === null || a.skill === b.skill)
}
export function grantState(grants: readonly SkillGrant[], permission: SkillPermission, scope: GrantScope): "none" | "exact" | "inherited" {
  if (grants.some(g => g.permission === permission && sameGrantScope(g.scope, scope))) return "exact"
  return grants.some(g => g.permission === permission && scopeCovers(g.scope, scope)) ? "inherited" : "none"
}
export function setExactGrant(grants: readonly SkillGrant[], permission: SkillPermission, scope: GrantScope, enabled: boolean): SkillGrant[] {
  if (!grantAllowedAt(permission, scope)) throw new Error("invalid grant scope")
  const next = grants.filter(g => g.permission !== permission || !sameGrantScope(g.scope, scope))
  if (enabled) next.push({ permission, scope: { ...scope } })
  if (next.length > 64) throw new Error("too many grants")
  return next
}
