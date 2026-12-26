<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue"
import { useElementSize, usePreferredReducedMotion } from "@vueuse/core"
import { useI18n } from "vue-i18n"
import { ChevronLeft, ChevronRight, X } from "lucide-vue-next"
import type { BrowserPage } from "@/shared/api/browser-contracts"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import TabIcon from "./TabIcon.vue"

const props = defineProps<{ pages: BrowserPage[]; selectedId: string; live: boolean }>()
const emit = defineEmits<{ select: [id: string]; close: [id: string] }>()
const { t } = useI18n()
const container = ref<HTMLElement>()
const strip = ref<HTMLElement>()
const { width } = useElementSize(container)
const motion = usePreferredReducedMotion()
const gap = 4
const arrow = 20
const overflow = computed(() => props.pages.length > 1 && props.pages.length * (118 + gap) > width.value + gap)
const available = computed(() => Math.max(0, width.value - (overflow.value ? 2 * (arrow + gap) : 0)))
const capacity = computed(() => Math.max(1, Math.floor((available.value + gap) / (118 + gap))))
// Fit whole tabs between fixed arrow slots at each scroll stop.
const tabWidth = computed(() => Math.min(208, (available.value + gap) / Math.max(1, Math.min(capacity.value, props.pages.length)) - gap))
const left = ref(false)
const right = ref(false)
let hoverTimer: number | undefined
function stop() { window.clearInterval(hoverTimer) }
function updateEdges() {
  const el = strip.value
  if (!el) return
  left.value = el.scrollLeft > 1
  right.value = el.scrollWidth - el.clientWidth - el.scrollLeft > 1
}
function move(direction: number) {
  const el = strip.value
  if (!el || !(direction < 0 ? left.value : right.value)) return stop()
  const step = tabWidth.value + gap
  el.scrollTo({ left: (Math.round(el.scrollLeft / step) + direction) * step,
    behavior: motion.value === "reduce" ? "instant" : "smooth" })
}
function hover(event: PointerEvent, direction: number) {
  stop()
  if (event.pointerType === "mouse") hoverTimer = window.setInterval(() => move(direction), 480)
}
function wheel(event: WheelEvent) {
  if (event.ctrlKey || event.shiftKey || Math.abs(event.deltaX) >= Math.abs(event.deltaY)) return
  const direction = Math.sign(event.deltaY)
  if (!(direction < 0 ? left.value : right.value)) return
  event.preventDefault()
  move(direction)
}
watch([() => width.value, () => props.selectedId, () => props.pages.length], async () => {
  await nextTick()
  const el = strip.value
  if (!el) return
  const index = props.pages.findIndex(p => p.page_id === props.selectedId)
  const step = tabWidth.value + gap
  const first = Math.round(el.scrollLeft / step)
  el.scrollLeft = Math.max(0, Math.min(index, Math.max(first, index - capacity.value + 1))) * step
  updateEdges()
}, { immediate: true, flush: "post" })
onBeforeUnmount(stop)
</script>
<template>
  <div ref="container" class="flex min-w-0 flex-1 items-center gap-1">
    <button v-if="overflow" type="button" class="ui-hover grid h-7 w-5 shrink-0 place-items-center rounded disabled:invisible"
      :aria-label="t('browser.tabsLeft')" :disabled="!left" @pointerenter="hover($event,-1)" @pointerleave="stop"
      @pointerdown="stop" @click="move(-1)"><ChevronLeft class="size-4" /></button>
    <div ref="strip" class="flex min-w-0 flex-1 snap-x snap-mandatory gap-1 overflow-x-auto"
      data-browser-tab-strip @scroll="updateEdges" @wheel="wheel">
        <div v-for="page in pages" :key="page.page_id" :data-tab-active="page.page_id === selectedId"
           :style="{ width: tabWidth + 'px' }"
          class="flex h-7 min-w-0 shrink-0 snap-start items-center gap-1 rounded-md border border-border px-1 text-[11px]"
          :class="page.page_id === selectedId ? 'bg-card ring-1 ring-inset ring-foreground/15 text-foreground' : 'text-muted-foreground ui-hover hover:text-foreground'">
          <Tooltip>
            <TooltipTrigger as-child><button type="button" class="flex min-w-0 flex-1 items-center gap-1.5 px-1 text-left" :aria-pressed="page.page_id === selectedId"
            @click="emit('select', page.page_id)">
              <TabIcon :page="page" />
              <span class="truncate">{{ page.title || page.label || t("browser.untitled") }}</span>
            </button></TooltipTrigger>
            <TooltipContent>{{ [page.title || page.label, page.url].filter(Boolean).join(' — ') }}</TooltipContent>
          </Tooltip>
          <Tooltip>
            <TooltipTrigger as-child><button type="button" class="grid size-5 shrink-0 place-items-center rounded ui-hover" :disabled="!live"
            :aria-label="t('browser.closeTabNamed', { name: page.title || page.label || t('browser.untitled') })" @click="emit('close', page.page_id)"><X class="size-3" /></button></TooltipTrigger>
            <TooltipContent>{{ t('browser.close') }}</TooltipContent>
          </Tooltip>
        </div>
    </div>
    <button v-if="overflow" type="button" class="ui-hover grid h-7 w-5 shrink-0 place-items-center rounded disabled:invisible"
      :aria-label="t('browser.tabsRight')" :disabled="!right" @pointerenter="hover($event,1)" @pointerleave="stop"
      @pointerdown="stop" @click="move(1)"><ChevronRight class="size-4" /></button>
  </div>
</template>

<style scoped>
[data-browser-tab-strip] { scrollbar-width: none; }
[data-browser-tab-strip]::-webkit-scrollbar { display: none; }
</style>