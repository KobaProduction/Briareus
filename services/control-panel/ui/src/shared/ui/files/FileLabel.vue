<script setup lang="ts">
import { ChevronDown, ChevronRight, File, Folder, FolderOpen } from "lucide-vue-next"
defineProps<{ name: string; folder: boolean; expanded?: boolean; folderLabel?: string; fileLabel?: string; slash?: boolean }>()
</script>
<template>
  <span class="flex min-w-0 items-center gap-1.5">
    <component v-if="folder && folderLabel" :is="expanded ? ChevronDown : ChevronRight" class="size-3 shrink-0 text-muted-foreground" />
    <component v-if="folder" :is="expanded ? FolderOpen : Folder" class="size-4 shrink-0 text-amber-600 dark:text-amber-400" />
    <File v-else class="size-4 shrink-0 text-muted-foreground" :class="{ 'ml-4': folderLabel }" />
    <span class="truncate whitespace-nowrap"><span v-if="folder && folderLabel" class="sr-only">{{ folderLabel }}: </span>{{ name }}{{ folder && slash ? '/' : '' }}</span>
    <span v-if="!folder && fileLabel" class="sr-only">{{ fileLabel }}</span>
  </span>
</template>
