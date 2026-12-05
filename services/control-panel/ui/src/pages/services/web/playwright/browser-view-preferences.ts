import { defineStore, storeToRefs } from "pinia"
import { panelPinia } from "@/shared/state/pinia"
import { browserPersistence } from "@/shared/state/persistence"
import { browserDisplayScale, type BrowserDisplayScale } from "@/shared/lib/browser-display"

const useBrowserViewPreferences = defineStore("browser-view-preferences", {
  state: (): { scale: BrowserDisplayScale } => ({ scale: "fit" }),
  persist: {
    key: "briareus:ui:browser-view:v1", storage: browserPersistence,
    pick: ["scale"],
    serializer: {
      serialize: JSON.stringify,
      deserialize: value => {
        const parsed: unknown = JSON.parse(value)
        return { scale: browserDisplayScale(parsed && typeof parsed === "object" && "scale" in parsed ? parsed.scale : undefined) }
      },
    },
  },
})
export const browserViewPreferences = storeToRefs(useBrowserViewPreferences(panelPinia))
