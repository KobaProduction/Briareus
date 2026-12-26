<script setup lang="ts">
import { computed } from "vue"
import { navigation } from "@/shared/navigation/router"
import GhidraProjects from "./GhidraProjects.vue"
import GhidraSettings from "./GhidraSettings.vue"
const section = computed(() => navigation.path.value.split("/")[2] === "settings" ? "settings" : "projects")
</script>
<template>
  <div class="space-y-5">
    <GhidraProjects v-if="section === 'projects'" />
    <GhidraSettings v-else />
  </div>
</template>
