<script setup lang="ts">
import { computed } from "vue"
import { Cable } from "lucide-vue-next"

const props = defineProps<{ serviceId: string }>()
// These SVGs are generated exports of the repository brand owner.
const assets = import.meta.glob<string>("../assets/services/*.svg", { eager: true, query: "?url", import: "default" })
const url = computed(() => {
  const name = props.serviceId === "analysis" ? "analysis-r" : props.serviceId
  return assets[`../assets/services/${name}.svg`]
})
</script>
<template>
  <img v-if="url" :src="url" alt="" width="24" height="24" class="size-6 shrink-0 object-contain" aria-hidden="true" />
  <Cable v-else class="size-4 shrink-0" aria-hidden="true" />
</template>
