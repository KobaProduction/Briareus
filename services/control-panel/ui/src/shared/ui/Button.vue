<script setup lang="ts">
import { computed } from "vue"

import { cn } from "@/shared/lib/utils"

const props = withDefaults(
  defineProps<{
    variant?: "default" | "ghost" | "outline" | "destructive"
    size?: "default" | "sm" | "icon"
    class?: string
    type?: "button" | "submit"
  }>(),
  { variant: "default", size: "default", type: "button" },
)

const classes = computed(() =>
  cn(
    "inline-flex items-center justify-center rounded-md text-sm font-medium transition-colors",
    "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50",
    props.variant === "default" && "bg-primary text-primary-foreground ui-solid [--solid-fill:var(--primary)]",
    props.variant === "ghost" && "ui-hover hover:text-accent-foreground",
    props.variant === "outline" && "border border-border bg-background ui-hover",
    props.variant === "destructive" && "bg-destructive text-destructive-foreground ui-solid [--solid-fill:var(--destructive)]",
    props.size === "default" && "h-9 px-4 py-2",
    props.size === "sm" && "h-8 px-3 text-xs",
    props.size === "icon" && "size-9",
    props.class,
  ),
)
</script>

<template>
  <button :type="type" :class="classes"><slot /></button>
</template>
