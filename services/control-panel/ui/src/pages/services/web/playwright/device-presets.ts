/** CSS viewport sizes, not physical display pixels or user-agent emulation. */
export const devicePresets = [
  { id: "desktop-hd", label: "HD", width: 1280, height: 720 },
  { id: "laptop", label: "Laptop", width: 1366, height: 768 },
  { id: "desktop", label: "Full HD", width: 1920, height: 1080 },
  { id: "desktop-qhd", label: "QHD", width: 2560, height: 1440 },
  { id: "desktop-4k", label: "4K UHD", width: 3840, height: 2160 },
  { id: "tablet", label: "iPad 4:3", width: 1024, height: 768 },
  { id: "ipad-mini", label: "iPad mini", width: 744, height: 1133 },
  { id: "galaxy-a07", label: "Galaxy A07", width: 360, height: 800 },
  { id: "redmi-a5", label: "Redmi A5", width: 360, height: 820 },
  { id: "galaxy-a56", label: "Galaxy A17 / A56", width: 384, height: 832 },
  { id: "iphone-16", label: "iPhone 16", width: 393, height: 852 },
  { id: "iphone-se", label: "iPhone SE", width: 375, height: 667 },
  { id: "iphone-16-pro-max", label: "iPhone 16 Pro Max", width: 440, height: 956 },
  { id: "pixel-9", label: "Pixel 9", width: 412, height: 915 },
  { id: "galaxy-s24", label: "Galaxy S24", width: 360, height: 780 },
  { id: "ipad-pro-11", label: "iPad Pro 11″", width: 834, height: 1194 },
] as const

export const defaultPinnedDevices = ["desktop-hd", "desktop", "desktop-4k"]
/** CSS resolution for the preview adapter, independent of the panel zoom. */
export function presetDpi(width: number, height: number) {
  const id = devicePresets.find(p => p.width === width && p.height === height)?.id
  if (id === "galaxy-a07" || id === "redmi-a5") return 192
  if (id === "galaxy-a56") return 270
  if (id === "iphone-16") return 288
  if (id === "ipad-mini" || id === "tablet") return 192
  return 96
}

export function fitPercent(panel: {width: number; height: number}, width: number, height: number) {
  return Math.round(100 * Math.min(1, panel.width / width, panel.height / height))
}

export function validPinnedDevices(value: unknown): string[] {
  if (!Array.isArray(value)) return [...defaultPinnedDevices]
  const known = new Set<string>(devicePresets.map(device => device.id))
  return [...new Set(value.filter((id): id is string => typeof id === "string" && known.has(id)))].slice(0, 5)
}
export function deviceViewport(id: string): { width: number; height: number } | undefined {
  return devicePresets.find(device => device.id === id)
}
