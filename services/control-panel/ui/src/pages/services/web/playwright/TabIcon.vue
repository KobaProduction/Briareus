<script setup lang="ts">
import { computed } from "vue"
import { Globe, Mail, ShoppingBag } from "lucide-vue-next"
import type { BrowserPage } from "@/shared/api/browser-contracts"

const props = defineProps<{ page: BrowserPage }>()
const host = computed(() => {
  try { return new URL(props.page.url || "").hostname } catch { return "" }
})
// Never request remote sites directly from the operator's browser.
const icon = computed(() => {
  const data = props.page.favicon
  if (data?.startsWith("data:image/png;base64,") && data.length <= 8192) return data
  return undefined
})
</script>
<template>
  <span class="grid size-3.5 shrink-0 place-items-center [&>svg]:size-3.5" aria-hidden="true">
    <img v-if="icon" class="size-3.5" :src="icon" alt="" />
    <ShoppingBag v-else-if="host === 'shop.briareus.test'" class="text-amber-500" />
    <Mail v-else-if="host === 'mail.briareus.test'" class="text-sky-500" />
    <Globe v-else class="text-muted-foreground" />
  </span>
</template>
