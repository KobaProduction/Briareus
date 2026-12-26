/** CSS viewport sizes, not physical display pixels or user-agent emulation. */
export const devicePresets = [
  { id: "iphone-se", label: "iPhone SE", width: 375, height: 667 },
  { id: "iphone-16", label: "iPhone 16", width: 393, height: 852 },
  { id: "iphone-16-pro-max", label: "iPhone 16 Pro Max", width: 440, height: 956 },
  { id: "pixel-9", label: "Pixel 9", width: 412, height: 915 },
  { id: "galaxy-s24", label: "Galaxy S24", width: 360, height: 780 },
  { id: "ipad-mini", label: "iPad mini", width: 744, height: 1133 },
  { id: "ipad-pro-11", label: "iPad Pro 11″", width: 834, height: 1194 },
  { id: "laptop", label: "Laptop", width: 1366, height: 768 },
  { id: "desktop", label: "Desktop FHD", width: 1920, height: 1080 },
  { id: "desktop-qhd", label: "Desktop QHD", width: 2560, height: 1440 },
] as const

export const defaultPinnedDevices = ["iphone-16", "ipad-mini", "desktop"]
export function validPinnedDevices(value: unknown): string[] {
  if (!Array.isArray(value)) return [...defaultPinnedDevices]
  const known = new Set<string>(devicePresets.map(device => device.id))
  return [...new Set(value.filter((id): id is string => typeof id === "string" && known.has(id)))].slice(0, 5)
}
export function deviceViewport(id: string): { width: number; height: number } | undefined {
  return devicePresets.find(device => device.id === id)
}
