<script setup lang="ts">
import { Popconfirm } from "ant-design-vue"
import { useI18n } from "vue-i18n"
import { limitKeys, resourceTargets } from "@/shared/api/resource-contracts"
import { resourceApi } from "@/shared/api/resource-controls"
import { bounds } from "./model"
import { useResourceEditor } from "./useResourceEditor"
const { t } = useI18n()
const { target, view, fields, pending, notice, load, save, valid, apply, canApply } = useResourceEditor(resourceApi)
</script>
<template>
  <section class="settings-card max-w-3xl">
    <h2>{{ t("resources.title") }}</h2>
    <p>{{ t("resources.hint") }}</p>
    <label class="setting-row"><b>{{ t("resources.service") }}</b>
      <select v-model="target"><option v-for="name in resourceTargets" :key="name" :value="name">{{ t("resources." + name) }}</option></select>
    </label>
    <p v-if="view">{{ t("resources.node") }}: {{ view.node }} · {{ t("resources.revision") }}: {{ view.saved?.revision ?? 0 }}</p>
    <form v-if="view" @submit.prevent="save">
      <fieldset :disabled="pending">
        <label v-for="key in limitKeys" :key="key" class="setting-row">
          <span><b>{{ t("resources." + key) }}</b><small>{{ t("resources.observed") }}: {{ view.observed?.[key] ?? t("resources." + (view.declared_modes?.[key] ?? "unknown")) }}</small></span>
          <input v-model.number="fields[key]" type="number" step="1" :min="bounds[key][0]" :max="bounds[key][1]" required />
        </label>
        <p>{{ t("resources.shmHint") }}</p>
        <button type="submit" :disabled="!valid">{{ t("resources.save") }}</button>
      </fieldset>
    </form>
    <p role="status">{{ notice ? t("resources." + notice) : "" }}</p>
    <p v-if="view?.stage">{{ t("resources.stage." + view.stage) }}</p>
    <p v-if="!view?.apply_available">{{ t("resources.unavailable") }}</p>
    <Popconfirm :title="t('resources.confirm')" :disabled="!canApply" @confirm="apply">
      <button type="button" :disabled="!canApply">{{ t("resources.apply") }}</button>
    </Popconfirm>
    <button type="button" :disabled="pending" @click="load">{{ t("resources.reload") }}</button>
  </section>
</template>
