<script setup lang="ts">
import { Ellipsis, FolderOpen, ListChecks, LogOut, RotateCw, Trash2 } from "lucide-vue-next"
import { DropdownMenuRoot, DropdownMenuTrigger, DropdownMenuPortal, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator } from "reka-ui"
import { useI18n } from "vue-i18n"
import Button from "@/shared/ui/Button.vue"

defineProps<{
  name: string; projectId?: string; disabled: boolean; open: boolean; row?: boolean; opening?: boolean; removable?: boolean; recoverable: boolean
}>()
const emit = defineEmits<{ jobs: []; release: []; restart: []; enter: []; remove: []; prepare: [] }>()
const { t } = useI18n()
</script>

<template>
  <DropdownMenuRoot @update:open="visible => { if (visible) emit('prepare') }">
    <DropdownMenuTrigger as-child>
      <Button :size="row ? 'icon' : 'sm'" :class="row ? 'size-8 shrink-0 rounded-md' : ''" variant="outline"
        :disabled="disabled" :data-project="projectId" :aria-label="t(row ? 'common.actions' : 'ghPolicy.more') + ' · ' + name">
        <Ellipsis class="size-4" /><span v-if="!row">{{ t('ghPolicy.more') }}</span>
      </Button>
    </DropdownMenuTrigger>
    <DropdownMenuPortal>
      <DropdownMenuContent align="end" :side-offset="5" class="z-50 grid max-w-[calc(100vw-2rem)] gap-1 rounded-lg border bg-popover p-1 text-sm text-popover-foreground shadow-md [&>[role=menuitem]]:flex [&>[role=menuitem]]:cursor-pointer [&>[role=menuitem]]:items-center [&>[role=menuitem]]:gap-2 [&>[role=menuitem]]:rounded [&>[role=menuitem]]:px-3 [&>[role=menuitem]]:py-2 [&>[role=menuitem]]:outline-none [&>[data-highlighted]]:bg-muted [&>[data-disabled]]:opacity-50">
        <DropdownMenuItem v-if="row" :disabled="opening" @select="emit('enter')"><FolderOpen class="size-4" />{{ t('analysis.open') }}</DropdownMenuItem>
        <DropdownMenuItem v-else @select="emit('jobs')"><ListChecks class="size-4" />{{ t('ghQueue.title') }}</DropdownMenuItem>
        <DropdownMenuItem v-if="open || row" :disabled="!open || disabled" @select="emit('release')">
          <LogOut class="size-4" />{{ t('analysis.release') }}
        </DropdownMenuItem>
        <DropdownMenuItem v-if="recoverable || row" :disabled="!recoverable || disabled" :class="{ 'text-destructive': !row }" @select="emit('restart')">
          <RotateCw class="size-4" />{{ t(row ? 'ghPolicy.restartProject' : 'ghPolicy.restart') }}
        </DropdownMenuItem>
        <template v-if="removable">
          <DropdownMenuSeparator class="my-0.5 h-px bg-border" />
          <DropdownMenuItem class="text-destructive" @select="emit('remove')"><Trash2 class="size-4" />{{ t('common.delete') }}</DropdownMenuItem>
        </template>
      </DropdownMenuContent>
    </DropdownMenuPortal>
  </DropdownMenuRoot>
</template>
