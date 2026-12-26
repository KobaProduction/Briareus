<script setup lang="ts">
import type { DialogContentEmits, DialogContentProps } from "reka-ui"
import type { HTMLAttributes } from "vue"
import { X } from "lucide-vue-next"
import { reactiveOmit } from "@vueuse/core"
import { cn } from "@/shared/lib/utils"
import {
  DialogClose,
  DialogContent,
  DialogPortal,
  useForwardPropsEmits,
} from "reka-ui"
import DialogOverlay from "./DialogOverlay.vue"

defineOptions({
  inheritAttrs: false,
})

const props = withDefaults(defineProps<DialogContentProps & { class?: HTMLAttributes["class"], busy?: boolean, closeLabel?: string, showCloseButton?: boolean }>(), {
  showCloseButton: true,
})
const emits = defineEmits<DialogContentEmits>()

const delegatedProps = reactiveOmit(props, "class", "busy", "closeLabel", "showCloseButton")

const forwarded = useForwardPropsEmits(delegatedProps, emits)

let previousFocus: HTMLElement | null = null
function rememberFocus() {
  previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null
}
function restoreFocus(event: Event) {
  if (previousFocus?.isConnected) {
    event.preventDefault()
    previousFocus.focus()
  }
}
function preventDismissWhileBusy(event: Event) {
  if (props.busy) event.preventDefault()
}
</script>

<template>
  <DialogPortal>
    <DialogOverlay />
    <DialogContent
      data-slot="dialog-content"
      :aria-busy="busy || undefined"
      :aria-describedby="undefined"
      @open-auto-focus="rememberFocus"
      @close-auto-focus="restoreFocus"
      @escape-key-down="preventDismissWhileBusy"
      @interact-outside="preventDismissWhileBusy"
      v-bind="{ ...$attrs, ...forwarded }"
      :class="
        cn(
          'bg-background data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95 fixed top-[50%] left-[50%] z-[900] grid w-full max-w-[calc(100%-2rem)] translate-x-[-50%] translate-y-[-50%] gap-4 rounded-lg border p-6 shadow-lg duration-200 sm:max-w-lg',
          props.class,
        )"
    >
      <slot />

      <DialogClose
        v-if="showCloseButton"
        :disabled="busy" data-slot="dialog-close"
        class="ring-offset-background focus:ring-ring data-[state=open]:bg-accent data-[state=open]:text-muted-foreground absolute top-4 right-4 rounded-xs opacity-70 transition-opacity hover:opacity-100 focus:ring-2 focus:ring-offset-2 focus:outline-hidden disabled:pointer-events-none [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4"
      >
        <X />
        <span class="sr-only">{{ closeLabel ?? 'Close' }}</span>
      </DialogClose>
    </DialogContent>
  </DialogPortal>
</template>
