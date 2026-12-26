<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { confirmAction } from "@/shared/ui/confirmation"
import AppDialog from "@/shared/ui/AppDialog.vue"
import Button from "@/shared/ui/Button.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import Textarea from "@/shared/ui/Textarea.vue"
import MarkdownPreview from "@/shared/ui/MarkdownPreview.vue"

const props = defineProps<{ open: boolean; modelValue: string; title: string; maxChars: number; disabled?: boolean }>()
const emit = defineEmits<{ close: []; apply: [value: string] }>()
const { t } = useI18n()
const draft = ref("")
const view = ref("edit")
watch(() => props.open, open => { if (open) { draft.value = props.modelValue; view.value = "edit" } }, { immediate: true })
const changed = computed(() => draft.value !== props.modelValue)
const count = computed(() => [...draft.value].length)
const valid = computed(() => count.value <= props.maxChars && draft.value.trim().length > 0)
async function close() {
  if (!changed.value) { emit("close"); return }
  await confirmAction(t("analyzerG.guidance.discardChanges"), async () => { emit("close") })
}
function apply() { if (valid.value) { emit("apply", draft.value); emit("close") } }
const tabs = computed(() => [{ id: "edit", label: t("analyzerG.guidance.editMarkdown") }, { id: "preview", label: t("analyzerG.guidance.previewMarkdown") }])
</script>
<template>
  <AppDialog :open="open" :title="title" width="980px" :busy="disabled" :close-label="t('common.close')" @close="close">
    <div class="space-y-4">
      <SectionTabs :model-value="view" :items="tabs" :label="title" @update:model-value="view = $event">
        <Textarea v-if="view === 'edit'" v-model="draft" :disabled="disabled" :rows="16" class="min-h-[40dvh] font-mono text-[13px] leading-6" />
        <MarkdownPreview v-else :source="draft" />
      </SectionTabs>
      <div class="flex flex-wrap items-center justify-between gap-3 border-t border-border pt-3">
        <p class="text-xs tabular-nums" :class="count > maxChars ? 'text-destructive' : 'text-muted-foreground'">{{ count }} / {{ maxChars }} {{ t('analyzerG.guidance.characters') }}</p>
        <div class="flex gap-2"><Button variant="outline" :disabled="disabled" @click="close">{{ t('common.cancel') }}</Button><Button :disabled="disabled || !valid" @click="apply">{{ t('analyzerG.guidance.applyMarkdown') }}</Button></div>
      </div>
    </div>
  </AppDialog>
</template>
