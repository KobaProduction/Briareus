import { defineStore } from "pinia"
import {
  panelApi,
  type ControlPanelBootstrap,
} from "../api/panel"
import { panelPinia } from "../state/pinia"
import { browserPersistence } from "../state/persistence"
import type { McpServiceDescriptor } from "./types"
import { groupedServices } from "./catalog"

const useCatalog = defineStore("mcp-service-catalog", {
  state: () => ({
    services: [] as McpServiceDescriptor[],
    checkedAt: "",
    publicOrigin: "",
    showUnavailable: false,
    collapsedGroups: [] as string[],
    loading: false,
    error: false,
    // Invalidates discovery responses when the authenticated session or source changes.
    requestEpoch: 0,
  }),
  getters: {
    groups: (state) => groupedServices(state.services, state.showUnavailable),
    connectedCount: (state) =>
      state.services.filter((service) => service.connected).length,
  },
  actions: {
    setGroupOpen(id: string, open: boolean): void {
      this.collapsedGroups = open
        ? this.collapsedGroups.filter((group) => group !== id)
        : [...new Set([...this.collapsedGroups, id])]
    },
    connected(id: string): boolean {
      return this.services.some(
        (service) => service.id === id && service.connected,
      )
    },
    service(id: string): McpServiceDescriptor | undefined {
      return this.services.find((service) => service.id === id)
    },
    accept(value: ControlPanelBootstrap): void {
      this.requestEpoch += 1
      this.loading = false
      this.services = Array.isArray(value.services) ? value.services : []
      this.checkedAt = value.checked_at ?? ""
      this.publicOrigin = value.node?.origin ?? ""
      this.error = false
    },
    clear(): void {
      this.requestEpoch += 1
      this.loading = false
      this.services = []
      this.checkedAt = ""
      this.publicOrigin = ""
      this.error = false
    },
    async refresh(): Promise<void> {
      if (this.loading) return
      const requestEpoch = ++this.requestEpoch
      this.loading = true
      try {
        const next = await panelApi.bootstrap({ notifyErrors: false })
        if (requestEpoch === this.requestEpoch) this.accept(next)
      } catch {
        if (requestEpoch === this.requestEpoch) this.error = true
      } finally {
        if (requestEpoch === this.requestEpoch) this.loading = false
      }
    },
  },
  persist: {
    key: "briareus:service-catalog-ui:v1",
    storage: browserPersistence,
    pick: ["showUnavailable", "collapsedGroups"],
  },
})
export function useServiceCatalog() {
  return useCatalog(panelPinia)
}
