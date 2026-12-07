import type { GrafanaPolicy, GrafanaToolRule } from "@/shared/api/settings"

// Preview only. The Hand applies the authoritative shared Rust contract.
export function effectiveGrafanaTools(rules: readonly GrafanaToolRule[], policy: GrafanaPolicy): string[] {
  const enabled = new Set(policy.enabled_categories)
  const disabled = new Set(policy.disabled_tools ?? [])
  const base = new Set(rules.filter(r => enabled.has(r.category) &&
    (r.read_only || policy.writes_enabled) && !disabled.has(r.name)).map(r => r.name))
  return rules.filter(r => base.has(r.name) &&
    (r.requires_categories ?? []).every(c => enabled.has(c)) &&
    (!(r.requires_any_tools?.length) || r.requires_any_tools.some(n => base.has(n))))
    .map(r => r.name)
}
