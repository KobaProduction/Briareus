import type { CallMetrics } from "@/shared/api/calls"

export function metricSeries({ days, step, as_of, rows }: CallMetrics) {
  const values = new Map(rows.filter(r => r.timeline === 1).map(r => [r.slot, r]))
  const count = days * 86400 / step
  const end = Math.floor(as_of / step) * step
  return Array.from({ length: count }, (_, i) => {
    const slot = end - (count - i - 1) * step
    return values.get(slot) ?? { slot, amount: 0, failures: 0, mean_ms: 0, peak_p95_ms: 0 }
  })
}

export function metricTotals(series: ReturnType<typeof metricSeries>) {
  const amount = series.reduce((n, r) => n + r.amount, 0)
  return {
    amount,
    failures: series.reduce((n, r) => n + r.failures, 0),
    max: Math.max(1, ...series.map(r => r.amount)),
    mean: series.reduce((n, r) => n + r.mean_ms * r.amount, 0) / Math.max(1, amount),
    peak: Math.max(0, ...series.map(r => r.peak_p95_ms)),
  }
}
