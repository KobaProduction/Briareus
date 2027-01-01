<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowUp, Folder, LoaderCircle, Play } from "lucide-vue-next"
import { controlPanelApi as api } from "@/shared/api/control-panel"
import Button from "@/shared/ui/Button.vue"
import { createUuid } from "@/shared/lib/uuid"

const props = defineProps<{ project: string; folder: string; generation: string; disabled: boolean }>()
const emit = defineEmits<{ cancel: []; submitted: []; busy: [value: boolean] }>()
const { t } = useI18n()
// A confirmed folder belongs to the project session that was inspected.
const project = props.project
const generation = props.generation
const verified = ref<string | null>(null)
const sameSession = () => !!generation && generation === props.generation && project === props.project
const scope = ref(props.folder)
const folders = ref<string[]>([])
const loading = ref(false)
const sending = ref(false)
const message = ref("")
const uncertain = ref(false)
const jobId = createUuid()
const parent = computed(() => scope.value.slice(0, scope.value.lastIndexOf("/")) || "/")
const canSubmit = computed(() => sameSession() && verified.value === scope.value && !props.disabled && !loading.value && !sending.value && !message.value)

async function browse(folder: string) {
  if (loading.value || sending.value || uncertain.value) return
  verified.value = null
  loading.value = true
  scope.value = folder
  folders.value = []
  message.value = ""
  try {
    const data = await api.analysisProject(project, folder)
    if (data.session.session !== "active" || !sameSession() || data.session.session_generation !== generation) {
      message.value = "session"
    } else if (data.warnings?.length || data.folder !== folder || !Array.isArray(data.files.folders)) {
      message.value = "unavailable"
    } else if (data.programs.length) {
      message.value = "openPrograms"
    } else {
      const prefix = folder === "/" ? "/" : folder + "/"
      folders.value = data.files.folders.filter((v): v is string => typeof v === "string")
        .map(v => v.startsWith("/") ? v : prefix + v)
        .filter(path => path.startsWith(prefix) && path.length > prefix.length)
      verified.value = folder
    }
  } catch { message.value = "unavailable" }
  finally { loading.value = false }
}

async function submit() {
  if (!canSubmit.value) return
  sending.value = true
  emit("busy", true)
  try {
    const reply = await api.startProjectAnalysis(project, jobId, scope.value, generation)
    if (reply.job_id !== jobId) throw Error()
    emit("submitted")
  } catch (e) {
    const status = e instanceof Error && "status" in e ? Number(e.status) : 0
    if (status === 409) message.value = "session"
    else if (status >= 400 && status < 500) message.value = "refused"
    else { uncertain.value = true; message.value = "unknown" }
  } finally { sending.value = false; emit("busy", false) }
}

onMounted(() => void browse(scope.value))
</script>

<template>
  <div class="grid min-w-0 gap-4 text-sm">
    <div class="space-y-1">
      <h3 class="font-semibold">{{ t('ghJobs.analysis') }}</h3>
      <p class="text-muted-foreground">{{ t('ghJobs.description') }}</p>
    </div>
    <div class="min-w-0 rounded-md border">
      <div class="flex items-center gap-2 bg-muted/50 px-3 py-2">
        <Button v-if="scope !== '/'" variant="outline" size="icon" class="size-8 shrink-0"
          :aria-label="t('ghJobs.up')" :disabled="loading || sending || uncertain" @click="browse(parent)">
          <ArrowUp class="size-4" />
        </Button>
        <span class="min-w-0 break-all font-medium">{{ scope === '/' ? t('ghJobs.whole') : scope }}</span>
        <LoaderCircle v-if="loading" class="size-4 shrink-0 animate-spin" :aria-label="t('common.loading')" />
      </div>
      <div v-if="folders.length" class="max-h-[36dvh] overflow-y-auto p-1">
        <Button v-for="path in folders" :key="path" variant="ghost" class="h-auto min-h-9 w-full justify-start gap-2 text-left"
          :disabled="sending || uncertain" @click="browse(path)">
          <Folder class="size-4 shrink-0 text-muted-foreground" />
          <span class="min-w-0 break-all">{{ path.split('/').pop() }}</span>
        </Button>
      </div>
    </div>
    <div v-if="message" role="alert" class="space-y-2 break-words text-destructive">
      <p>{{ t('ghJobs.' + message) }}</p>
      <code v-if="uncertain" class="break-all text-xs">{{ jobId }}</code>
      <Button v-if="message === 'unavailable'" size="sm" variant="outline" @click="browse(scope)">{{ t('common.retry') }}</Button>
    </div>
    <div class="flex flex-wrap justify-end gap-2">
      <Button variant="outline" :disabled="sending" @click="emit('cancel')">{{ t('ghJobs.back') }}</Button>
      <Button :disabled="!canSubmit" class="gap-2" @click="submit">
        <component :is="sending ? LoaderCircle : Play" class="size-4" :class="{ 'animate-spin': sending }" />
        {{ t(scope === '/' ? 'ghJobs.startProject' : 'ghJobs.startFolder') }}
      </Button>
    </div>
  </div>
</template>
