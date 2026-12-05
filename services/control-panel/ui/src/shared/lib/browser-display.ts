export type BrowserDisplayScale = "fit" | number

/** UI-only preference, independent from the remote Chromium viewport. */
export function browserDisplayScale(value: unknown): BrowserDisplayScale {
  return typeof value === "number" && Number.isInteger(value) && value >= 25 && value <= 200
    ? value : "fit"
}

export function scaledFrameSize(viewport: { w: number; h: number }, scale: BrowserDisplayScale) {
  if (scale === "fit") return undefined
  return { width: `${viewport.w * scale / 100}px`, height: `${viewport.h * scale / 100}px` }
}
