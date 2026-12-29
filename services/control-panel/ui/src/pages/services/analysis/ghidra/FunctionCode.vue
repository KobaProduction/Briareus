<script setup lang="ts">
import { computed, nextTick, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { useElementSize } from "@vueuse/core"
import { ChevronDown, ChevronUp, Copy, Search, WrapText, X } from "lucide-vue-next"
import { notifications } from "@/shared/notifications/bus"
import type { AnalysisCall, AnalysisFunction } from "@/shared/api/analysis"
import Button from "@/shared/ui/Button.vue"
import { codeLines, message, type Destination } from "./browser-state"

const tones: Record<string, string> = {
  flow: "text-violet-700 dark:text-violet-300", type: "text-teal-700 dark:text-teal-300",
  note: "italic text-muted-foreground", num: "text-orange-700 dark:text-orange-300",
  str: "text-emerald-700 dark:text-emerald-300",
}
const props = defineProps<{ fn: AnalysisFunction; position: Destination }>()
const emit = defineEmits<{ jump: [target: AnalysisCall] }>()
const { t } = useI18n()
const code = ref<HTMLElement>()
const input = ref<HTMLInputElement>()
const current = ref(0)
const search = ref("")
const { width } = useElementSize(code)
const customWrap = ref<boolean>()
const wrap = computed(() => customWrap.value ?? width.value < 580)
const finding = ref(false)
const lines = computed(() => codeLines(props.fn.pseudocode, props.fn.calls))
const matches = computed(() => {
  const filter = search.value.toLowerCase()
  return new Set(filter ? lines.value.flatMap((line, i) => line.text.toLowerCase().includes(filter) ? [i + 1] : []) : [])
})
async function goto(n: number) {
  current.value = n
  await nextTick()
  const row = code.value?.children[n - 1] as HTMLElement | undefined
  if (row && code.value) code.value.scrollTop = Math.max(0, row.offsetTop - code.value.clientHeight / 3)
}
async function find() {
  finding.value = !finding.value
  if (!finding.value) search.value = ""
  await nextTick()
  input.value?.focus()
}
function step(up: boolean) {
  const numbers = [...matches.value]
  if (!numbers.length) return
  if (up) numbers.reverse()
  void goto(numbers.find(n => up ? n < current.value : n > current.value) ?? numbers[0])
}
async function copy() {
  try { await navigator.clipboard.writeText(props.fn.pseudocode); notifications.success(t("ghEditor.copied")) }
  catch (error) { notifications.warning(message(error)) }
}
onMounted(() => {
  if (!code.value) return
  if (props.position.top != null) {
    current.value = props.position.line || 0
    code.value.scrollTo(props.position.left || 0, props.position.top)
  } else if (props.position.line) void goto(props.position.line)
})
defineExpose({ goto, find, position: () => ({ top: code.value?.scrollTop, left: code.value?.scrollLeft, line: current.value }) })
</script>
<template>
  <div class="flex min-h-0 min-w-0 flex-1 flex-col">
    <div class="flex min-h-11 items-center gap-1 border-b border-border bg-muted/30 px-2">
      <template v-if="finding">
        <input ref="input" v-model="search" :placeholder="t('ghEditor.find')" :aria-label="t('ghEditor.find')" class="min-w-0 flex-1 rounded border border-input bg-background px-2 py-1 text-sm" @keydown.enter.prevent="step($event.shiftKey)" @keydown.esc.stop="find" />
        <span class="text-xs tabular-nums">{{ matches.size }}</span>
        <Button size="icon" variant="ghost" :aria-label="t('analysis.previous')" @click="step(true)"><ChevronUp class="size-4"/></Button>
        <Button size="icon" variant="ghost" :aria-label="t('analysis.next')" @click="step(false)"><ChevronDown class="size-4"/></Button>
        <Button size="icon" variant="ghost" :aria-label="t('common.close')" @click="find"><X class="size-4"/></Button>
      </template>
      <template v-else>
        <div class="min-w-0 flex-1 truncate font-mono text-xs font-medium" :title="fn.signature || fn.name">{{ fn.signature || fn.name }}</div>
        <Button size="icon" variant="ghost" class="size-8" :aria-label="t('ghEditor.find')" :title="t('ghEditor.find')" @click="find"><Search class="size-4"/></Button>
        <Button size="icon" variant="ghost" class="size-8" :class="(wrap) ? 'bg-muted text-primary' : ''" :aria-label="t('ghEditor.wrap')" :title="t('ghEditor.wrap')" :aria-pressed="wrap" @click="customWrap = !wrap"><WrapText class="size-4"/></Button>
        <Button size="icon" variant="ghost" class="size-8" :aria-label="t('ghEditor.copy')" :title="t('ghEditor.copy')" @click="copy"><Copy class="size-4"/></Button>
      </template>
    </div>
    <div v-if="fn.pseudocode" ref="code" tabindex="0" role="region" :aria-label="t('analysis.view_pseudocode')" class="relative min-h-0 flex-1 overflow-auto overscroll-contain bg-background py-3 font-mono text-[13px] leading-[1.65] outline-primary [tab-size:4]" @keydown.ctrl.f.prevent="find">
      <div v-for="(line, index) in lines" :key="index" class="flex min-w-full hover:bg-muted/50" :class="[wrap ? 'w-full' : 'w-max', current === index + 1 ? 'bg-primary/10' : matches.has(index + 1) ? 'bg-amber-400/20' : '']" @click="current = index + 1">
        <span aria-hidden="true" class="sticky left-0 z-[1] mr-3 min-w-11 select-none border-r border-border bg-card pr-2 text-right text-xs leading-[1.8] tabular-nums text-muted-foreground">{{ index + 1 }}</span>
        <code class="min-w-0 pr-5" :class="wrap ? 'whitespace-pre-wrap [overflow-wrap:anywhere]' : 'whitespace-pre'"><template v-for="(part, j) in line.parts" :key="j"><button v-if="part.call" type="button" class="inline max-w-full cursor-pointer rounded-sm text-left font-semibold underline decoration-dotted underline-offset-4 outline-primary hover:bg-primary/10 hover:decoration-solid" :class="part.call.kind === 'external' ? 'text-amber-800 dark:text-amber-300' : 'text-blue-700 dark:text-sky-300'" :title="[t('ghEditor.' + part.call.kind), part.call.library, part.call.program, part.call.address].filter(Boolean).join(' · ')" @click.stop="current = index + 1; emit('jump', part.call)">{{ part.text }}</button><span v-else :class="part.tone && tones[part.tone]">{{ part.text }}</span></template></code>
      </div>
    </div>
    <p v-else class="p-3 text-sm text-muted-foreground">{{ t('ghEditor.noCode') }}</p>
  </div>
</template>
