<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import type { ProjectStatistics } from "@/shared/api/analysis"

const props = defineProps<{ snapshot: ProjectStatistics }>()
const { t, locale } = useI18n()
const date = (ms: number) => new Date(ms).toLocaleString(locale.value, { dateStyle: "short", timeStyle: "medium" })
const saves = computed(() => props.snapshot.modules
  .flatMap(row => row.modified_ms && row.modified_ms > 0 ? [{ path: row.path, time: row.modified_ms }] : [])
  .sort((a, b) => b.time - a.time).slice(0, 10))
</script>

<template>
  <div class="min-w-0 space-y-5 text-sm">
    <section>
      <h3 class="font-medium">{{ t("ghStats.changes") }}</h3>
      <p v-if="!snapshot.recent_changes?.length" class="mt-1 text-xs text-muted-foreground">{{ t("ghStats.noChanges") }}</p>
      <template v-else>
        <p class="mt-1 text-xs text-muted-foreground">{{ t("ghStats.lastDay") }}</p>
        <ol class="mt-2 max-h-[42dvh] divide-y overflow-y-auto overscroll-contain pr-2">
          <li v-for="event in snapshot.recent_changes" :key="event.path + ':' + event.observed_ms" class="space-y-2 py-3">
            <div class="flex flex-wrap items-baseline justify-between gap-x-3">
              <strong class="break-all font-medium">{{ event.path }}</strong>
              <time class="text-xs tabular-nums text-muted-foreground" :title="t('ghStats.observed')">{{ date(event.observed_ms) }}</time>
            </div>
            <dl class="space-y-1 text-xs">
              <div v-for="change in event.changes" :key="change.field" class="flex items-baseline justify-between gap-2">
                <dt class="text-muted-foreground">{{ t("ghStats." + change.field) }}</dt>
                <dd class="shrink-0 tabular-nums">
                  <span class="sr-only">{{ t("ghStats.before") }}</span>{{ change.before.toLocaleString(locale) }}
                  <span aria-hidden="true"> → </span>
                  <span class="sr-only">{{ t("ghStats.after") }}</span><b>{{ change.after.toLocaleString(locale) }}</b>
                  <span class="ml-1 inline-block min-w-9 rounded bg-muted px-1 text-center">{{ (change.after - change.before).toLocaleString(locale, { signDisplay: 'always' }) }}</span>
                </dd>
              </div>
            </dl>
          </li>
        </ol>
      </template>
    </section>
    <section>
      <h3 class="font-medium">{{ t("ghStats.saves") }}</h3>
      <ul v-if="saves.length" class="mt-2 divide-y text-xs">
        <li v-for="save in saves" :key="save.path" class="flex flex-wrap items-baseline justify-between gap-x-3 py-2">
          <span class="break-all">{{ save.path }}</span>
          <time class="tabular-nums text-muted-foreground">{{ date(save.time) }}</time>
        </li>
      </ul>
      <p v-else class="mt-1 text-xs text-muted-foreground">{{ t("ghStats.noSave") }}</p>
    </section>
  </div>
</template>
