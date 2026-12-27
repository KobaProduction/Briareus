<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed } from "vue"
import { Info, LockKeyhole, LockKeyholeOpen, LoaderCircle } from "lucide-vue-next"
import { PopoverRoot, PopoverAnchor, PopoverTrigger, PopoverPortal, PopoverContent } from "reka-ui"
import { useI18n } from "vue-i18n"
import type { BrowserConnectionDetails } from "@/shared/api/browser-contracts"

const props = defineProps<{
  scheme: "http" | "https" | "internal" | "unknown"
  open: boolean
  loading: boolean
  details: BrowserConnectionDetails | null
}>()
const emit = defineEmits<{ "update:open": [value: boolean] }>()
const { t, locale } = useI18n()
const state = computed(() => props.details?.state)
const insecure = computed(() => props.scheme === "http" || state.value === "insecure" || state.value === "insecure-broken" || Boolean(props.details?.certificate?.network_error))
const verified = computed(() => props.scheme === "https" && state.value === "secure" && Boolean(props.details?.certificate) && !props.details?.certificate?.network_error)
const schemeLabel = computed(() => t(`browser.connection_${props.scheme}`))
const label = computed(() => t(verified.value ? "browser.connectionVerified" : props.scheme === "https" && insecure.value ? "browser.connectionWarning" : `browser.connection_${props.scheme}`))
const rows = computed(() => {
  const cert = props.details?.certificate
  if (!cert) return []
  const date = (value: number | undefined) => typeof value === "number" && Number.isFinite(value)
    ? new Intl.DateTimeFormat(locale.value, { dateStyle: "medium", timeStyle: "short" }).format(new Date(value * 1000)) : undefined
  return [
    { label: t("browser.certificateSubject"), value: cert.subject },
    { label: t("browser.certificateIssuer"), value: cert.issuer },
    { label: t("browser.certificateValidFrom"), value: date(cert.valid_from) },
    { label: t("browser.certificateValidTo"), value: date(cert.valid_to) },
    { label: t("browser.connectionProtocol"), value: cert.protocol },
    { label: t("browser.connectionCipher"), value: cert.cipher },
    { label: t("browser.certificateError"), value: cert.network_error },
  ].filter(row => row.value !== undefined && row.value !== "")
})
</script>

<template>
  <PopoverRoot :open="open" @update:open="emit('update:open', $event)">
    <!-- Tooltip and Popover provide independent Reka positioning contexts.
         Anchor the Popover outside Tooltip's context, keeping one button. -->
    <PopoverAnchor as-child>
      <span class="mr-1 inline-flex shrink-0">
        <Tooltip :disabled="open">
          <TooltipTrigger as-child><PopoverTrigger as-child>
            <button type="button" class="grid size-6 shrink-0 place-items-center rounded-full text-muted-foreground ui-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring"
              :class="scheme === 'http' && 'text-amber-600 dark:text-amber-400'"
              :aria-label="schemeLabel" data-browser-connection-scheme :data-scheme="scheme">
              <LockKeyhole v-if="scheme === 'https'" class="size-3.5" />
              <LockKeyholeOpen v-else-if="scheme === 'http'" class="size-3.5" />
              <Info v-else class="size-3.5" />
            </button>
          </PopoverTrigger></TooltipTrigger>
          <TooltipContent side="bottom">{{ schemeLabel }}</TooltipContent>
        </Tooltip>
      </span>
    </PopoverAnchor>
    <PopoverPortal>
      <PopoverContent align="start" side="bottom" :side-offset="8" :collision-padding="8"
        class="z-50 max-h-[70dvh] w-80 max-w-[calc(100vw-1rem)] overflow-y-auto rounded-xl border border-border bg-popover p-3 text-xs text-popover-foreground shadow-xl outline-none"
        data-browser-connection-details>
        <div class="flex items-center gap-2 font-semibold"><component :is="insecure ? LockKeyholeOpen : verified ? LockKeyhole : Info" class="size-4 shrink-0" />{{ t('browser.connectionDetails') }}</div>
        <p class="mt-2 leading-relaxed" :class="insecure && 'text-amber-600 dark:text-amber-400'" data-browser-connection-description>{{ label }}</p>
        <template v-if="scheme === 'https'">
          <p v-if="loading" role="status" class="mt-3 flex items-center gap-2 text-muted-foreground"><LoaderCircle class="size-3.5 animate-spin" />{{ t('browser.connectionReading') }}</p>
          <template v-else-if="rows.length">
            <div class="mt-3 border-t border-border pt-3 font-medium">{{ t('browser.certificateDetails') }}</div>
            <dl class="mt-2 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-2">
              <template v-for="row in rows" :key="row.label"><dt class="text-muted-foreground">{{ row.label }}</dt><dd class="break-all">{{ row.value }}</dd></template>
            </dl>
            <p class="mt-3 text-muted-foreground">{{ t('browser.connectionSnapshot') }}</p>
          </template>
          <p v-else class="mt-3 text-muted-foreground">{{ t('browser.certificateUnavailable') }}</p>
        </template>
      </PopoverContent>
    </PopoverPortal>
  </PopoverRoot>
</template>
