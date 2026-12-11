const displayNames: Record<string, string> = {
  ai: "AI", api: "API", devops: "DevOps", github: "GitHub",
  gitlab: "GitLab", mcp: "MCP", oauth: "OAuth", openipc: "OpenIPC", ui: "UI",
}
export function skillLabel(value: string): string {
  return value.split(/[-_]+/).filter(Boolean).map(part =>
    displayNames[part.toLowerCase()] ?? (part === part.toUpperCase() ? part : part.charAt(0).toUpperCase() + part.slice(1)),
  ).join(" ")
}
export function skillCountForm(count: number, locale: string): "one" | "few" | "many" | "other" {
  // VueI18n's default three-choice pipe rule is not Russian CLDR plural
  // logic: e.g. four was rendered as '4 навыков'. Select actual categories.
  const category = new Intl.PluralRules(locale).select(count)
  return category === "one" || category === "few" || category === "many" ? category : "other"
}
export function normalizeSkillSearch(value: string): string {
  return value.toLowerCase().replace(/[-_]+/g, " ").trim()
}
