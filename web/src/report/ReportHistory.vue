<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { hex, ProseText, safeText, type Lang } from '@/modules/Runs'
import { StatusBadge } from '@/modules/Ui'

const props = defineProps<{
  history: Schemas['ProjectHistory']
  lang: Lang
}>()

const ru = computed(() => props.lang === 'ru')

const groups = computed(() => {
  const h = props.history
  const c = h.counts
  const r = ru.value
  return [
    { k: 'n', l: r ? 'Новые' : 'NEW', n: c.new, a: h.new ?? [], link: true },
    { k: 'r', l: r ? 'Оставшиеся' : 'REMAINING', n: c.remaining, a: h.remaining ?? [], link: true },
    { k: 'f', l: r ? 'Исправленные' : 'FIXED', n: c.fixed, a: h.fixed ?? [], link: false },
    ...(c.not_comparable
      ? [
          {
            k: 'x',
            l: r ? 'Несравнимые' : 'NOT COMPARABLE',
            n: c.not_comparable,
            a: h.not_comparable ?? [],
            link: false,
          },
        ]
      : []),
  ]
})
</script>

<template>
  <section data-section="history" class="space-y-4">
    <p v-if="!history.compared_run_id" class="lead-note">
      {{
        ru
          ? 'Первое ревью проекта — предыдущего прогона нет.'
          : 'First project review — no earlier run to compare.'
      }}
    </p>
    <template v-else>
      <p class="report-kicker">
        {{ ru ? 'История проекта' : 'Project history' }} / {{ safeText(history.compared_run_id)
        }}{{ history.compared_head ? ` · ${hex(history.compared_head).slice(0, 12)}` : '' }}
      </p>
      <ul class="lead-counts">
        <li v-for="g in groups" :key="g.k">
          <span class="lead-count-value">{{ g.n }}</span><span>{{ g.l }}</span>
        </li>
      </ul>
      <template v-for="g in groups" :key="g.k">
        <div v-if="g.a.length" class="space-y-1">
          <h3 class="report-kicker text-muted-foreground">{{ g.l }} ({{ g.a.length }})</h3>
          <ul class="space-y-1 text-sm">
            <li
              v-for="item in g.a"
              :key="`${g.k}:${item.finding_id}:${item.fingerprint}`"
              class="flex flex-wrap items-baseline gap-2"
            >
              <StatusBadge :value="item.severity" />
              <a v-if="g.link" :href="`#finding-${item.finding_id}`" class="underline"
                ><ProseText :text="item.title"
              /></a>
              <ProseText v-else :text="item.title" />
              <span v-if="item.path" class="font-mono text-xs break-all text-muted-foreground">
                {{ safeText(item.path) }}{{ item.line ? `:${item.line}` : '' }}
              </span>
              <span v-if="item.reason" class="text-xs text-muted-foreground"
                >— <ProseText :text="item.reason"
              /></span>
            </li>
          </ul>
        </div>
      </template>
    </template>
  </section>
</template>
