import type { GrafanaPolicy, GrafanaToolRule, GrafanaWritePermission } from "@/shared/api/settings"

// Preview only. The Hand applies the authoritative shared Rust contract.
export function grafanaWritePermission(name: string, policy: GrafanaPolicy): GrafanaWritePermission {
  return policy.write_permissions?.[name] ?? (policy.writes_enabled ? "allow" : policy.ask_for_write_permission ? "ask" : "deny")
}

export function effectiveGrafanaTools(rules: readonly GrafanaToolRule[], policy: GrafanaPolicy): string[] {
  const enabled = new Set(policy.enabled_categories)
  const disabled = new Set(policy.disabled_tools ?? [])
  const base = new Set(rules.filter(r => enabled.has(r.category) && !disabled.has(r.name) &&
    (r.read_only || grafanaWritePermission(r.name, policy) === "allow")).map(r => r.name))
  return rules.filter(r => base.has(r.name) &&
    (r.requires_categories ?? []).every(c => enabled.has(c)) &&
    (!(r.requires_any_tools?.length) || r.requires_any_tools.some(n => base.has(n))))
    .map(r => r.name)
}

// Module exposure is independent of permission to execute a tool.
// A disabled module removes all of its read and write methods from discovery.
// A per-tool deny remains an execution rule, not a catalog visibility switch.
export function publishedGrafanaTools(rules: readonly GrafanaToolRule[], policy: GrafanaPolicy): string[] {
  const modules = new Set(policy.enabled_categories)
  return rules.filter(rule => modules.has(rule.category)).map(rule => rule.name)
}
