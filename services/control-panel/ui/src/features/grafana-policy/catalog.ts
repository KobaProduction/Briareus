import type { GrafanaPolicy, GrafanaToolRule } from "@/shared/api/settings"

// This is a catalog-visibility preview only. The Grafana Hand owns and checks
// effective execution permission at every tools/call; do not mirror it in UI.
export function publishedGrafanaTools(
  rules: readonly GrafanaToolRule[],
  policy: Pick<GrafanaPolicy, "enabled_categories">,
): string[] {
  const modules = new Set(policy.enabled_categories)
  return rules.filter(rule => modules.has(rule.category)).map(rule => rule.name)
}
