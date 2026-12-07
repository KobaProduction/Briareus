<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown } from "lucide-vue-next"
import { PopoverRoot, PopoverAnchor, PopoverTrigger, PopoverPortal, PopoverContent } from "reka-ui"
import Tooltip from "@/shared/ui/Tooltip.vue"
import { skillCountForm, skillLabel } from "./skill-presentation"

const props = defineProps<{ name: string; skills: { name: string; description: string }[] }>()
const { t, locale } = useI18n()
const countLabel = computed(() => t("skills.skillCountForm." + skillCountForm(props.skills.length, locale.value), { count: props.skills.length }))
const open = ref(false)
const hint = computed(() => {
  const labels = props.skills.slice(0, 8).map(s => skillLabel(s.name))
  if (props.skills.length > 8) labels.push(t("skills.moreSkills", { count: props.skills.length - 8 }))
  return labels.join(" · ")
})
</script>
<template>
  <PopoverRoot v-model:open="open">
    <PopoverAnchor as-child>
      <span class="inline-flex min-w-0">
        <Tooltip :label="hint" :disabled="open" side="bottom">
          <PopoverTrigger as-child>
            <button type="button" class="inline-flex min-h-8 items-center gap-1 rounded-md px-1 text-xs text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('skills.packageContents', { name: skillLabel(name) })">
              {{ countLabel }}<ChevronDown class="size-3 shrink-0" />
            </button>
          </PopoverTrigger>
        </Tooltip>
      </span>
    </PopoverAnchor>
    <PopoverPortal>
      <PopoverContent align="start" side="bottom" :side-offset="6" :collision-padding="8" class="z-50 max-h-[60dvh] w-80 max-w-[calc(100vw-1rem)] overflow-y-auto rounded-lg border border-border bg-popover p-3 text-popover-foreground shadow-lg outline-none" :aria-label="t('skills.packageContents', { name: skillLabel(name) })">
        <h4 class="mb-2 text-sm font-medium">{{ skillLabel(name) }}</h4>
        <ul class="divide-y divide-border">
          <li v-for="item in skills" :key="item.name" class="py-2"><p class="break-words text-sm font-medium">{{ skillLabel(item.name) }}</p><p class="break-words text-xs text-muted-foreground">{{ item.description }}</p></li>
        </ul>
      </PopoverContent>
    </PopoverPortal>
  </PopoverRoot>
</template>
