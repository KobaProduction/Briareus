<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import type { AccountPayload } from "@/shared/api/accounts"
import Button from "@/shared/ui/Button.vue"
import { credentialLabel, maxPrivateKeyBytes, normalizePrivateKey, usesGitHubPrivateKey, validPrivateKey } from "./model/provider-auth"

const props = defineProps<{ form: AccountPayload; keepExisting: boolean }>()
const emit = defineEmits<{ change: [value: string]; busy: [value: boolean]; invalid: [value: boolean] }>()
const { t } = useI18n()
const privateKey = computed(() => usesGitHubPrivateKey(props.form))
const label = computed(() => t(credentialLabel(props.form)))
const pasteOpen = ref(false)
const fileName = ref("")
const fileError = ref("")
let generation = 0

function cancelRead(): void {
  generation += 1
  emit("busy", false)
}
function change(value: string): void {
  cancelRead()
  fileName.value = ""
  fileError.value = ""
  emit("invalid", false)
  emit("change", value)
}
async function readKey(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ""
  if (!file) return
  const run = ++generation
  fileError.value = ""
  fileName.value = ""
  emit("busy", true)
  emit("invalid", false)
  // Clear a previous draft key; block submission if replacement fails.
  emit("change", "")
  try {
    if (file.size > maxPrivateKeyBytes) throw new Error("size")
    const value = normalizePrivateKey(await file.text())
    if (run !== generation) return
    if (!validPrivateKey(value)) throw new Error("format")
    fileName.value = file.name
    pasteOpen.value = false
    emit("change", value)
  } catch {
    if (run === generation) {
      fileError.value = "accounts.invalidPrivateKeyFile"
      emit("invalid", true)
    }
  } finally {
    if (run === generation) emit("busy", false)
  }
}
watch(() => props.form.credential, value => {
  if (!value) fileName.value = ""
})
onBeforeUnmount(() => { cancelRead(); emit("invalid", false) })
</script>

<template>
  <div class="min-w-0 space-y-2 sm:col-span-2 text-sm">
    <template v-if="privateKey">
      <div class="font-medium">{{ label }} <span v-if="keepExisting" class="font-normal text-muted-foreground">({{ t('accounts.leaveBlank') }})</span></div>
      <input type="file" accept=".pem,.key,application/x-pem-file" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 text-sm file:mr-3 file:rounded file:border-0 file:bg-accent file:px-2 file:py-1 file:text-foreground" :aria-label="t('accounts.choosePrivateKey')" @change="readKey" />
      <div v-if="fileName" class="flex min-w-0 items-center gap-2">
        <Tooltip :disabled="!(fileName)">
          <TooltipTrigger as-child><span class="min-w-0 truncate text-muted-foreground">{{ fileName }}</span></TooltipTrigger>
          <TooltipContent>{{ fileName }}</TooltipContent>
        </Tooltip>
        <Button size="sm" variant="ghost" @click="change('')">{{ t('accounts.clearPrivateKey') }}</Button>
      </div>
      <Button size="sm" variant="outline" :aria-expanded="pasteOpen" @click="pasteOpen = !pasteOpen">{{ t(pasteOpen ? 'accounts.hidePrivateKey' : 'accounts.pastePrivateKey') }}</Button>
      <textarea v-if="pasteOpen" :value="form.credential" :aria-label="label" autocomplete="off" autocapitalize="off" spellcheck="false" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 min-h-28 font-mono text-xs" placeholder="-----BEGIN RSA PRIVATE KEY-----" @input="change(($event.target as HTMLTextAreaElement).value)" />
      <div v-if="fileError" class="flex flex-wrap items-center gap-2">
        <p role="alert" class="text-destructive">{{ t(fileError) }}</p>
        <Button size="sm" variant="ghost" @click="change('')">{{ t('accounts.clearPrivateKey') }}</Button>
      </div>
      <p class="text-xs text-muted-foreground">{{ t('accounts.privateKeyHint') }}</p>
    </template>
    <label v-else class="block space-y-1">
      <span>{{ label }} {{ keepExisting ? `(${t('accounts.leaveBlank')})` : '' }}</span>
      <input :value="form.credential" type="password" autocomplete="new-password" autocapitalize="off" spellcheck="false" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" @input="change(($event.target as HTMLInputElement).value)" />
    </label>
  </div>
</template>
