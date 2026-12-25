<script setup lang="ts">
import { ref } from "vue"
import { confirmAction } from "@/shared/ui/confirmation"
import { useI18n } from "vue-i18n"
import { ChevronDown, ChevronUp, SlidersHorizontal } from "lucide-vue-next"
import Button from "@/shared/ui/Button.vue"
import GuidancePanel from "@/pages/settings/interface/GuidancePanel.vue"

const props = defineProps<{ hand: string }>()
const { t } = useI18n()
const expanded = ref(false)
const editor = ref<{ hasUnsavedChanges: () => boolean } | null>(null)
async function toggle() {
  if (expanded.value && editor.value?.hasUnsavedChanges()) {
    await confirmAction(t("analysis.discardWorkbenchChanges"), async () => { expanded.value = false })
    return
  }
  expanded.value = !expanded.value
}
</script>

<template>
  <section class="mb-4 rounded-lg border border-border bg-card/60" :aria-label="t('analyzerG.guidance.heading')">
    <div class="flex min-h-12 items-center justify-between gap-3 px-3 sm:px-4">
      <div class="flex min-w-0 items-center gap-2 text-sm">
        <SlidersHorizontal class="size-4 shrink-0 text-muted-foreground" />
        <span class="font-medium">{{ t('analyzerG.guidance.heading') }}</span>
        <span class="hidden text-xs text-muted-foreground sm:inline">{{ t('analyzerG.guidance.handSpecificHint') }}</span>
      </div>
      <Button size="sm" variant="ghost" :aria-expanded="expanded" :aria-controls="`service-guidance-${props.hand}`" @click="toggle">
        {{ expanded ? t('analyzerG.guidance.collapse') : t('analyzerG.guidance.expand') }}
        <ChevronUp v-if="expanded" class="ms-1 size-4" /><ChevronDown v-else class="ms-1 size-4" />
      </Button>
    </div>
    <div v-if="expanded" :id="`service-guidance-${props.hand}`" class="border-t border-border p-3 sm:p-4">
      <GuidancePanel ref="editor" :hand="props.hand" embedded />
    </div>
  </section>
</template>
