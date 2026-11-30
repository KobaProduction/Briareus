<script setup lang="ts">
import { nextTick, watch } from "vue"
import { AlertDialogRoot, AlertDialogPortal, AlertDialogOverlay, AlertDialogContent, AlertDialogTitle, AlertDialogDescription, AlertDialogCancel } from "reka-ui"
import { useI18n } from "vue-i18n"
import { activeConfirmation, acceptConfirmation, cancelConfirmation } from "./confirmation"
import Button from "./Button.vue"
const { t } = useI18n()
let previousFocus: HTMLElement | null = null
watch(activeConfirmation, (request, previous) => {
  if (request && !previous) previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null
  if (request && previous && request.phase !== "running")
    void nextTick(() => document.getElementById("confirmation-cancel")?.focus())
}, { flush: "sync" })
function restoreFocus(): void { if (previousFocus?.isConnected) previousFocus.focus() }
function focusCancel(event: Event): void {
  event.preventDefault()
  document.getElementById("confirmation-cancel")?.focus()
}
</script>
<template>
  <AlertDialogRoot :open="Boolean(activeConfirmation)">
    <AlertDialogPortal>
      <AlertDialogOverlay class="fixed inset-0 z-[1000] bg-black/60 backdrop-blur-[1px]" />
      <AlertDialogContent @open-auto-focus="focusCancel" @close-auto-focus.prevent="restoreFocus" @escape-key-down.prevent="cancelConfirmation" class="fixed left-1/2 top-1/2 z-[1001] w-[calc(100%_-_2rem)] max-w-md -translate-x-1/2 -translate-y-1/2 rounded-xl border border-border bg-card p-6 text-foreground shadow-2xl">
        <AlertDialogTitle class="text-lg font-semibold">{{ t("common.confirm") }}</AlertDialogTitle>
        <AlertDialogDescription class="mt-3 whitespace-pre-wrap break-words text-sm text-muted-foreground">{{ activeConfirmation?.message }}</AlertDialogDescription>
        <p v-if="activeConfirmation?.phase === 'running'" role="status" class="mt-3 text-sm text-muted-foreground">{{ t("confirmations.running") }}</p>
        <p v-if="activeConfirmation?.phase === 'failed'" role="alert" class="mt-3 text-sm text-destructive">{{ t("confirmations.failed") }}</p>
        <div class="mt-6 flex justify-end gap-2">
          <AlertDialogCancel as-child>
            <Button id="confirmation-cancel" variant="outline" :disabled="activeConfirmation?.phase === 'running'" @click="cancelConfirmation">{{ t(activeConfirmation?.phase === "failed" ? "common.close" : "common.cancel") }}</Button>
          </AlertDialogCancel>
          <Button v-if="activeConfirmation?.phase !== 'failed'" variant="destructive" :disabled="activeConfirmation?.phase !== 'confirm'" @click="acceptConfirmation">{{ t("common.confirm") }}</Button>
        </div>
      </AlertDialogContent>
    </AlertDialogPortal>
  </AlertDialogRoot>
</template>
