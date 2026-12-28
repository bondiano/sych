<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { StatusBadge, statusLabel } from '@/modules/Ui'

import type { Lang } from '../i18n'
import { hex, safeText } from '../report'
import {
  formatDurationMs,
  formatScalarDiff,
  identityLabel,
  verdictReason,
  verdictStatus,
} from '../runtimeFormat'
import ProseText from './ProseText.vue'

const props = defineProps<{
  decisions: Schemas['RuntimeDecision'][]
  comparisons: Schemas['ObservationComparison'][]
  language?: Lang
}>()

const ru = computed(() => props.language === 'ru')
</script>

<template>
  <div class="space-y-4">
    <section v-if="decisions.length" class="space-y-2">
      <h3 class="font-medium">
        {{ ru ? 'Классификация стабильности' : 'Stability classification' }}
      </h3>
      <div class="divide-y rounded-lg border bg-card">
        <article v-for="(d, idx) in decisions" :key="`d-${idx}`" class="space-y-2 p-4 text-sm">
          <div class="flex flex-wrap items-center gap-2">
            <StatusBadge :value="verdictStatus(d.verdict)" />
            <StatusBadge v-if="verdictReason(d.verdict)" :value="verdictReason(d.verdict)" />
            <span class="font-mono text-xs font-medium">
              {{ identityLabel(d.base_identity, d.head_identity) }}
            </span>
            <span class="ml-auto text-xs text-muted-foreground tabular-nums">
              base {{ d.base_attempts }}× · head {{ d.head_attempts }}× ·
              {{ formatDurationMs(d.total_elapsed_ms) }}
            </span>
          </div>
          <p class="text-muted-foreground"><ProseText :text="d.stopping_reason" /></p>
          <ul v-if="d.violated_expectations?.length" class="space-y-1 text-xs">
            <li
              v-for="(v, vIdx) in d.violated_expectations"
              :key="`${v.observation_id}-${vIdx}`"
              class="rounded bg-muted/50 px-2.5 py-1"
            >
              <span class="font-mono">{{ safeText(v.observation_id) }}</span>:
              <ProseText :text="v.description" /> — {{ safeText(v.actual) }}
            </li>
          </ul>
          <details v-if="d.masked_fields?.length" class="text-xs">
            <summary class="cursor-pointer text-muted-foreground">
              {{ ru ? 'Маскированные поля' : 'Masked volatile fields' }} ({{
                d.masked_fields.length
              }})
            </summary>
            <ul class="mt-1 space-y-1">
              <li
                v-for="(m, mIdx) in d.masked_fields"
                :key="`${m.observation_id}-${m.field}-${mIdx}`"
              >
                <StatusBadge :value="m.masked ? 'COMPLETED' : 'UNKNOWN'" />
                <span class="ml-1 font-mono"
                  >{{ safeText(m.observation_id) }}.{{ safeText(m.field) }}</span
                >
                — {{ safeText(m.reason) }}
              </li>
            </ul>
          </details>
        </article>
      </div>
    </section>

    <section v-if="comparisons.length" class="space-y-2">
      <h3 class="font-medium">
        {{ ru ? 'Сравнение base и head' : 'Base vs head runtime observations' }}
      </h3>
      <div class="divide-y rounded-lg border bg-card">
        <article v-for="(c, idx) in comparisons" :key="`c-${idx}`" class="space-y-2 p-4 text-sm">
          <div class="flex flex-wrap items-center gap-2">
            <StatusBadge :value="c.status" />
            <span class="font-mono text-xs font-medium">
              {{ identityLabel(c.base_identity, c.head_identity) }}
            </span>
            <span
              v-if="c.base_identity || c.head_identity"
              class="ml-auto font-mono text-xs text-muted-foreground"
            >
              <template v-if="c.base_identity">
                base {{ hex(c.base_identity.commit_oid).slice(0, 7) }}
              </template>
              <template v-if="c.base_identity && c.head_identity"> → </template>
              <template v-if="c.head_identity">
                head {{ hex(c.head_identity.commit_oid).slice(0, 7) }}
              </template>
            </span>
          </div>
          <div
            v-for="(diff, dIdx) in c.diffs ?? []"
            :key="`${diff.observation_id}-${dIdx}`"
            class="space-y-1.5 rounded-md border p-3 text-xs"
          >
            <div class="flex flex-wrap gap-2">
              <span class="font-mono font-medium">{{ safeText(diff.observation_id) }}</span>
              <span
                v-if="diff.exit_code_base !== undefined || diff.exit_code_head !== undefined"
                class="text-muted-foreground tabular-nums"
              >
                exit {{ diff.exit_code_base ?? '—' }} → {{ diff.exit_code_head ?? '—' }}
              </span>
            </div>
            <table v-if="diff.scalar_diffs?.length" class="w-full text-left">
              <thead class="border-b text-muted-foreground">
                <tr>
                  <th class="py-1 pr-2 font-medium">{{ ru ? 'Поле' : 'Field' }}</th>
                  <th class="py-1 pr-2 font-medium">{{ ru ? 'Тип' : 'Change' }}</th>
                  <th class="py-1 pr-2 font-medium">Base</th>
                  <th class="py-1 font-medium">Head</th>
                </tr>
              </thead>
              <tbody class="divide-y font-mono">
                <tr v-for="(sd, sIdx) in diff.scalar_diffs" :key="`${sd.field}-${sIdx}`">
                  <td class="py-1 pr-2">{{ formatScalarDiff(sd).field }}</td>
                  <td class="py-1 pr-2 font-sans">{{ formatScalarDiff(sd).change }}</td>
                  <td class="py-1 pr-2 break-all">{{ formatScalarDiff(sd).base ?? '—' }}</td>
                  <td class="py-1 break-all">{{ formatScalarDiff(sd).head ?? '—' }}</td>
                </tr>
              </tbody>
            </table>
            <p v-if="diff.event_diff" class="text-muted-foreground">
              {{ ru ? 'События' : 'Events' }} ({{ statusLabel(diff.event_diff.kind) }}): #{{
                diff.event_diff.first_divergent_index
              }}
              ({{ diff.event_diff.base_len }} → {{ diff.event_diff.head_len }})
            </p>
          </div>
          <ul v-if="c.gaps?.length" class="space-y-1 text-xs">
            <li v-for="(g, gIdx) in c.gaps" :key="`${g.code}-${gIdx}`">
              <span class="font-mono">{{ g.code }}</span>
              <span v-if="g.observation_id" class="font-mono text-muted-foreground">
                ({{ safeText(g.observation_id) }}) </span
              >:
              <ProseText :text="g.detail" />
            </li>
          </ul>
          <p v-if="c.truncation_notes?.length" class="text-xs text-muted-foreground">
            {{ c.truncation_notes.map(safeText).join(' · ') }}
          </p>
        </article>
      </div>
    </section>
  </div>
</template>
