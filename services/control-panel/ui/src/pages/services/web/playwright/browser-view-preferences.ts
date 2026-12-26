import { defineStore, storeToRefs } from "pinia"
import { panelPinia } from "@/shared/state/pinia"
import { browserPersistence } from "@/shared/state/persistence"
import { defaultPinnedDevices, validPinnedDevices } from "./device-presets"
import { browserDisplayScale, type BrowserDisplayScale } from "@/shared/lib/browser-display"

const useBrowserViewPreferences = defineStore("browser-view-preferences", {
  state: (): { scale: BrowserDisplayScale; pinnedDevices: string[] } => ({ scale: "fit", pinnedDevices: [...defaultPinnedDevices] }),
  persist: {
    key: "briareus:ui:browser-view:v1", storage: browserPersistence,
    pick: ["scale", "pinnedDevices"],
    serializer: {
      serialize: JSON.stringify,
      deserialize: value => {
        const parsed: unknown = JSON.parse(value)
        return {
          scale: browserDisplayScale(parsed && typeof parsed === "object" && "scale" in parsed ? parsed.scale : undefined),
          pinnedDevices: validPinnedDevices(parsed && typeof parsed === "object" && "pinnedDevices" in parsed ? parsed.pinnedDevices : undefined),
        }
      },
    },
  },
})
export const browserViewPreferences = storeToRefs(useBrowserViewPreferences(panelPinia))
