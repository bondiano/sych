<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { StatusBadge } from '@/modules/Ui'

import type { Lang } from '../i18n'
import { safeText, type AnyCodeLinks } from '../report'
import CodePlace from './CodePlace.vue'
import ProseText from './ProseText.vue'

const props = defineProps<{
  report: Schemas['RequirementsReport']
  links?: AnyCodeLinks
  language?: Lang
}>()

const ru = computed(() => props.language === 'ru')
</script>

<template>
  <div class="space-y-3 text-sm">
    <p class="text-xs text-muted-foreground">
      {{ ru ? 'Источник' : 'Source' }}:
      <span class="font-mono">{{ safeText(report.source_label) }}</span> ·
      {{ report.criteria_count }} {{ ru ? 'критериев' : 'criteria' }}
    </p>
    <p
      v-if="report.truncated && report.truncation_note"
      class="rounded-md border border-dashed px-3 py-2 text-xs text-muted-foreground"
    >
      <ProseText :text="report.truncation_note" />
    </p>
    <div v-if="report.rows.length" class="overflow-x-auto rounded-lg border bg-card">
      <table class="w-full text-left text-sm">
        <thead class="border-b text-xs text-muted-foreground">
          <tr>
            <th class="px-3 py-2 font-medium">{{ ru ? 'Статус' : 'Status' }}</th>
            <th class="px-3 py-2 font-medium">{{ ru ? 'Требование' : 'Requirement' }}</th>
            <th class="px-3 py-2 font-medium">{{ ru ? 'Обоснование' : 'Evidence' }}</th>
          </tr>
        </thead>
        <tbody class="divide-y">
          <tr v-for="row in report.rows" :key="row.criterion_id">
            <td class="px-3 py-2 align-top">
              <StatusBadge :value="row.status" />
              <div class="mt-1 font-mono text-xs text-muted-foreground">
                {{ safeText(row.criterion_id) }} (L{{ row.source_lines.start }}–{{
                  row.source_lines.end
                }})
              </div>
            </td>
            <td class="max-w-md px-3 py-2 align-top"><ProseText :text="row.text" /></td>
            <td class="max-w-lg space-y-1.5 px-3 py-2 align-top">
              <p class="text-muted-foreground"><ProseText :text="row.rationale" /></p>
              <div
                v-if="row.runtime_check"
                class="space-y-1 rounded bg-muted/40 px-2.5 py-1.5 text-xs"
              >
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="font-medium">{{ ru ? 'Runtime-ожидания' : 'Runtime check' }}:</span>
                  <StatusBadge :value="row.runtime_check.verdict" />
                  <span v-if="row.runtime_check.gap_code" class="font-mono text-muted-foreground">
                    {{ safeText(row.runtime_check.gap_code) }}
                  </span>
                </div>
                <p class="text-muted-foreground"><ProseText :text="row.runtime_check.detail" /></p>
                <ul v-if="row.runtime_check.field_outcomes?.length" class="space-y-0.5">
                  <li
                    v-for="outcome in row.runtime_check.field_outcomes"
                    :key="outcome.expectation_id"
                    class="flex flex-wrap items-center gap-1.5"
                  >
                    <StatusBadge :value="outcome.verdict" />
                    <span class="font-mono">{{ safeText(outcome.field_label) }}</span>
                    <span class="text-muted-foreground">
                      — <ProseText :text="outcome.detail" />
                    </span>
                  </li>
                </ul>
              </div>
              <ul v-if="row.anchors?.length" class="space-y-0.5 text-xs">
                <li
                  v-for="a in row.anchors"
                  :key="`${a.side}:${a.path}:${a.start_line}-${a.end_line}`"
                >
                  <CodePlace :code="a" :links="links" />
                </li>
              </ul>
              <p v-if="row.manual_reason" class="text-xs text-muted-foreground">
                <strong class="text-foreground">{{ ru ? 'Ручная проверка' : 'Manual' }}:</strong>
                <ProseText :text="row.manual_reason" />
              </p>
              <p v-if="row.remaining_question" class="text-xs text-muted-foreground">
                <strong class="text-foreground">{{ ru ? 'Вопрос' : 'Question' }}:</strong>
                <ProseText :text="row.remaining_question" />
              </p>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <ul v-if="report.gaps?.length" class="space-y-0.5 text-xs text-muted-foreground">
      <li v-for="g in report.gaps" :key="g">• <ProseText :text="g" /></li>
    </ul>
    <ul v-if="report.dropped_citations?.length" class="space-y-0.5 text-xs text-muted-foreground">
      <li v-for="d in report.dropped_citations" :key="d">• <ProseText :text="d" /></li>
    </ul>
  </div>
</template>
