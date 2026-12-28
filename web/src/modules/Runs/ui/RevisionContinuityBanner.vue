<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { StatusBadge } from '@/modules/Ui'

import type { Lang } from '../i18n'

const props = defineProps<{
  continuity: Schemas['RevisionContinuityCounts']
  language?: Lang
}>()

const hasAny = computed(
  () =>
    props.continuity.advice_revisions +
      props.continuity.confirmed_advice_regressions +
      (props.continuity.new_occurrences_elsewhere ?? 0) +
      (props.continuity.unlinked_prior_claims ?? 0) >
    0,
)

const l = computed(() =>
  props.language === 'ru'
    ? {
        heading: 'Связь с предыдущими советами Sych',
        revised: 'пересмотренных советов',
        regressions: 'подтверждённых регрессий после прошлых советов',
        elsewhere: 'новых повторений в других местах',
        unlinked: 'непривязанных ссылок на прошлые ревизии',
      }
    : {
        heading: 'Continuity with earlier Sych advice',
        revised: 'revised earlier advice',
        regressions: 'confirmed regressions from earlier advice',
        elsewhere: 'new occurrences elsewhere',
        unlinked: 'unlinked prior claims',
      },
)
</script>

<template>
  <section
    v-if="hasAny"
    class="space-y-2 rounded-lg border bg-card p-4 text-sm"
    data-section="revision-continuity"
  >
    <h3 class="font-medium">{{ l.heading }}</h3>
    <div class="flex flex-wrap items-center gap-3 text-xs">
      <span v-if="continuity.advice_revisions" class="inline-flex items-center gap-1.5">
        <StatusBadge value="ADVICE_REVISION" />
        <span class="tabular-nums">{{ continuity.advice_revisions }} {{ l.revised }}</span>
      </span>
      <span v-if="continuity.confirmed_advice_regressions" class="inline-flex items-center gap-1.5">
        <StatusBadge value="ADVICE_REGRESSION" />
        <span class="tabular-nums">
          {{ continuity.confirmed_advice_regressions }} {{ l.regressions }}
        </span>
      </span>
      <span v-if="continuity.new_occurrences_elsewhere" class="inline-flex items-center gap-1.5">
        <StatusBadge value="NEW_OCCURRENCE_ELSEWHERE" />
        <span class="tabular-nums">
          {{ continuity.new_occurrences_elsewhere }} {{ l.elsewhere }}
        </span>
      </span>
      <span v-if="continuity.unlinked_prior_claims" class="text-muted-foreground tabular-nums">
        {{ continuity.unlinked_prior_claims }} {{ l.unlinked }}
      </span>
    </div>
  </section>
</template>
