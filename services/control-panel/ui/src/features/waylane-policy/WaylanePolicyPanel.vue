<script setup lang="ts">
import { computed, watch } from "vue"
import { useI18n } from "vue-i18n"
import type { AccountRecord } from "@/shared/api/accounts"
import { nodeOperations } from "@/shared/api/waylane"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import { deviceDraft, mayKeepHwid } from "./model"
import { usePolicy } from "./use-policy"

const props = defineProps<{ account: AccountRecord }>()
const { t } = useI18n()
const { snapshot, draft, saving, loading, dirty, stale, saved, error, input, load, save } = usePolicy(props.account)
const emit = defineEmits<{ "draft-state": [state: { dirty: boolean; saving: boolean }] }>()
watch([dirty, saving], ([changed, busy]) => {
  emit("draft-state", { dirty: changed, saving: busy })
}, { immediate: true, flush: "sync" })
const hasDefault = computed(() => draft.value.devices.some(device => device.alias === null))
const namedCount = computed(() => draft.value.devices.filter(device => device.alias !== null).length)
const field = "block w-full min-w-0 rounded-md border border-input bg-background px-3 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
</script>

<template>
  <section class="min-w-0 space-y-4 rounded-xl border border-border p-4 text-sm">
    <div>
      <h3 class="font-semibold">{{ t("waylane.permissions") }}</h3>
      <p class="mt-1 leading-6 text-muted-foreground">{{ t("waylane.policy") }}</p>
    </div>
    <p v-if="!account.enabled" role="status">{{ t("waylane.disabled") }}</p>
    <p v-else-if="loading" role="status">{{ t("common.loading") }}</p>
    <template v-else>
      <p v-if="error || stale" role="alert" class="text-destructive">{{ t(error || "waylane.conflict") }}</p>
      <Button v-if="stale" size="sm" variant="outline" @click="load">
        {{ t(dirty ? "waylane.discardAndLoad" : "common.retry") }}
      </Button>
      <form v-if="snapshot" class="min-w-0 space-y-4" @submit.prevent="save">
        <fieldset :disabled="saving || stale" class="min-w-0 space-y-3">
          <legend class="mb-1 font-medium">{{ t("waylane.nodes") }}</legend>
          <p v-if="!draft.nodes.length" class="text-muted-foreground">{{ t("waylane.noChanges") }}</p>
          <div v-for="(node, i) in draft.nodes" :key="i" class="min-w-0 space-y-3 rounded-lg border border-border p-3">
            <label class="block space-y-1">
              <span>{{ t("waylane.nodeUuid") }}</span>
              <input v-model="node.id" :class="field" autocomplete="off" spellcheck="false" maxlength="36" required />
            </label>
            <div class="flex flex-wrap items-center gap-3">
              <label v-for="action in nodeOperations" :key="action" class="inline-flex items-center gap-2">
                <input v-model="node.operations" type="checkbox" :value="action" />
                <span>{{ t('waylane.' + action) }}</span>
              </label>
              <Button variant="ghost" size="sm" class="text-destructive" @click="draft.nodes.splice(i, 1)">{{ t("common.delete") }}</Button>
            </div>
          </div>
          <Button size="sm" variant="outline" :disabled="draft.nodes.length >= 512" @click="draft.nodes.push({ id: '', operations: [] })">{{ t("waylane.addNode") }}</Button>
        </fieldset>

        <fieldset :disabled="saving || stale" class="min-w-0 space-y-3 border-t border-border pt-3">
          <legend class="font-medium">{{ t("waylane.devices") }}</legend>
          <p class="break-words text-muted-foreground">{{ account.external_id || t("waylane.noSubscription") }}</p>
          <p v-if="account.external_id" class="text-muted-foreground">{{ t("waylane.registrationHint") }}</p>
          <div v-for="(device, i) in draft.devices" :key="i" class="min-w-0 space-y-3 rounded-lg border border-border p-3">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <h4 class="font-medium">{{ t(device.alias === null ? "waylane.defaultDevice" : "waylane.namedDevice") }}</h4>
              <Button variant="ghost" size="sm" class="text-destructive" @click="draft.devices.splice(i, 1)">{{ t("common.delete") }}</Button>
            </div>
            <div class="grid min-w-0 grid-cols-1 gap-3 md:grid-cols-2">
              <label v-if="device.alias !== null" class="min-w-0 space-y-1">
                <span>{{ t("waylane.alias") }}</span>
                <input v-model="device.alias" :class="field" autocomplete="off" maxlength="64" required />
              </label>
              <label class="min-w-0 space-y-1">
                <span>{{ t("waylane.origin") }}</span>
                <input v-model="device.feed_origin" :class="field" type="url" autocomplete="off" placeholder="https://feed.example.test" required />
              </label>
              <label class="min-w-0 space-y-1">
                <span>User-Agent</span>
                <input v-model="device.user_agent" :class="field" maxlength="512" autocomplete="off" required />
              </label>
              <label class="min-w-0 space-y-1">
                <span>HWID</span>
                <input v-model="device.hwid" :class="field" type="password" autocomplete="new-password" maxlength="512"
                  :required="!mayKeepHwid(snapshot, device, account.external_id)"
                  :placeholder="mayKeepHwid(snapshot, device, account.external_id) ? t('waylane.keep') : ''" />
              </label>
            </div>
            <div class="flex items-center justify-between gap-2">
              <span>{{ t("waylane.registration") }}</span>
              <Switch v-model="device.allow_registration" :disabled="stale || saving"
                :aria-label="t('waylane.registration') + ' ' + (device.alias || t('waylane.defaultDevice'))" />
            </div>
          </div>
          <div v-if="account.external_id" class="flex flex-wrap gap-2">
            <Button v-if="!hasDefault" size="sm" variant="outline" @click="draft.devices.push(deviceDraft(null))">{{ t("waylane.addDefault") }}</Button>
            <Button size="sm" variant="outline" :disabled="namedCount >= 32" @click="draft.devices.push(deviceDraft(''))">{{ t("waylane.addDevice") }}</Button>
          </div>
        </fieldset>

        <p v-if="dirty && !input" role="status" class="text-muted-foreground">{{ t("waylane.validation") }}</p>
        <p v-if="saved && !dirty && !stale" role="status" class="text-muted-foreground">{{ t("waylane.saved") }}</p>
        <div v-if="dirty && !stale" class="flex flex-wrap gap-2">
          <Button type="submit" :disabled="saving || !input">{{ t("common.save") }}</Button>
          <Button variant="outline" :disabled="saving" @click="load">{{ t("common.cancel") }}</Button>
        </div>
      </form>
    </template>
  </section>
</template>
