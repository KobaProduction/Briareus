import { uiPreferences } from "./preferences"

export function formatDate(value: unknown): string {
  if (typeof value !== "string" || !value) return "—"
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString(uiPreferences.locale.value === "ru" ? "ru-RU" : "en-US")
}

export function formatBytes(value: unknown): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—"
  let size = value
  const units = ["B", "KiB", "MiB", "GiB", "TiB"]
  let index = 0
  while (size >= 1024 && index < units.length - 1) { size /= 1024; index += 1 }
  return `${formatNumber(size, index === 0 ? 0 : 1)} ${units[index]}`
}

export function textValue(value: unknown): string {
  if (value === null || value === undefined || value === "") return "—"
  if (typeof value === "object") return JSON.stringify(value)
  return String(value)
}


export function formatNumber(value: number, digits = 0): string {
  return new Intl.NumberFormat(uiPreferences.locale.value === "ru" ? "ru-RU" : "en-US", {
    minimumFractionDigits: digits, maximumFractionDigits: digits,
  }).format(value)
}

export function formatDuration(value: unknown, unit: "millisecond" | "second" = "millisecond", digits = 1): string {
  if (typeof value !== "number" || !Number.isFinite(value)) return "—"
  return new Intl.NumberFormat(uiPreferences.locale.value === "ru" ? "ru-RU" : "en-US", {
    style: "unit", unit, unitDisplay: "short", minimumFractionDigits: digits, maximumFractionDigits: digits,
  }).format(value)
}
