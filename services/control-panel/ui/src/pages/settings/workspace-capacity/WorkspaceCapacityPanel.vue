<script setup lang="ts">
import { useI18n } from "vue-i18n"
import { InputNumber } from "ant-design-vue"
import Button from "@/shared/ui/Button.vue"
import { notifications } from "@/shared/notifications/bus"
import { useWorkspaceCapacity } from "./useWorkspaceCapacity"

const { t } = useI18n()
const { snapshot, draft, busy, error, dirty, stale, canSave, load, reset, save } = useWorkspaceCapacity()

function edit(value: unknown): void {
  draft.value = typeof value === "number" ? value : null
}

async function submit(): Promise<void> {
  if (await save()) notifications.success(t("notifications.saved"))
}
</script>

<template>
  <section class="settings-card max-w-3xl" aria-labelledby="workspace-capacity-title">
    <h2 id="workspace-capacity-title">{{ t("workspaceCapacity.title") }}</h2>
    <p class="text-sm text-muted-foreground">{{ t("workspaceCapacity.description") }}</p>
    <p v-if="error" role="alert" class="text-sm text-destructive">
      {{ t(`workspaceCapacity.${error}`) }}
    </p>
    <Button v-if="error === 'unavailable'" variant="outline" size="sm" :disabled="busy !== null" @click="load">
      {{ t("common.retry") }}
    </Button>
    <p v-if="!snapshot && busy" role="status">{{ t("common.loading") }}</p>
    <form v-if="snapshot" class="space-y-4" @submit.prevent="submit">
      <dl class="flex flex-wrap gap-6" aria-live="polite">
        <div><dt>{{ t("workspaceCapacity.limit") }}</dt><dd>{{ snapshot.desired_count }}</dd></div>
        <div><dt>{{ t("workspaceCapacity.inUse") }}</dt><dd>{{ snapshot.active_count }}</dd></div>
        <div><dt>{{ t("workspaceCapacity.available") }}</dt><dd>{{ snapshot.available_count }}</dd></div>
      </dl>
      <div class="setting-row flex-wrap gap-3">
        <label for="workspace-capacity-count">
          <b>{{ t("workspaceCapacity.limit") }}</b>
          <small id="workspace-capacity-range">
            {{ t("workspaceCapacity.range", { min: Math.max(snapshot.min_count, snapshot.active_count), max: snapshot.max_count }) }}
          </small>
        </label>
        <div class="flex flex-wrap items-center gap-2">
          <InputNumber
            id="workspace-capacity-count"
            aria-describedby="workspace-capacity-range"
            :value="draft ?? undefined"
            :min="Math.max(snapshot.min_count, snapshot.active_count)"
            :max="snapshot.max_count"
            :step="1"
            :disabled="busy === 'saving'"
            class="w-24"
            @update:value="edit"
          />
          <Button type="submit" size="sm" :disabled="!canSave || busy !== null">{{ t("common.save") }}</Button>
          <Button v-if="dirty" variant="outline" size="sm" :disabled="busy === 'saving'" @click="reset">
            {{ t("workspaceCapacity.discard") }}
          </Button>
        </div>
      </div>
      <p v-if="stale" role="status" class="text-sm text-muted-foreground">
        {{ t("workspaceCapacity.staleDraft") }}
      </p>
    </form>
  </section>
</template>
