<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { StatusBadge } from '@/modules/Ui'

import type { Lang } from '../i18n'
import { hex, safeHttpUrl, safeText, type AnyCodeLinks } from '../report'
import CodePlace from './CodePlace.vue'
import ProseText from './ProseText.vue'

const props = defineProps<{
  revisionLink?: Schemas['RevisionLink'] | null
  invariant?: Schemas['InvariantLink'] | null
  keptCheck?: Schemas['KeptCheckOrigin'] | null
  links?: AnyCodeLinks
  language?: Lang
}>()

const priorUrl = computed(() => {
  const raw = props.revisionLink?.prior_comment_url
  return raw ? safeHttpUrl(raw) : undefined
})

const l = computed(() =>
  props.language === 'ru'
    ? {
        priorRevision: 'Прошлая ревизия',
        priorAdvice: 'Прошлый совет',
        openPrior: 'Открыть прошлый комментарий',
        invariant: 'Бизнес-инвариант',
        mismatch: 'Наблюдаемое расхождение',
        sources: 'Источники инварианта',
        focusedTest: 'Фокусный тест',
        keptCheck: 'Сохранённый регрессионный сценарий',
      }
    : {
        priorRevision: 'Prior revision',
        priorAdvice: 'Earlier advice',
        openPrior: 'View earlier comment',
        invariant: 'Business invariant',
        mismatch: 'Observable mismatch',
        sources: 'Invariant sources',
        focusedTest: 'Focused test',
        keptCheck: 'Replayed kept check',
      },
)
</script>

<template>
  <div v-if="revisionLink || invariant || keptCheck" class="space-y-2.5 text-xs">
    <div v-if="revisionLink" class="space-y-1.5 rounded-md border bg-muted/30 p-3">
      <div class="flex flex-wrap items-center gap-2">
        <StatusBadge :value="revisionLink.relation" />
        <span
          v-if="
            revisionLink.prior_review_revision !== null &&
            revisionLink.prior_review_revision !== undefined
          "
          class="text-muted-foreground tabular-nums"
        >
          {{ l.priorRevision }} #{{ revisionLink.prior_review_revision }}
        </span>
        <a
          v-if="priorUrl"
          :href="priorUrl"
          target="_blank"
          rel="noopener noreferrer"
          class="underline decoration-muted-foreground/40 underline-offset-2 hover:decoration-current"
        >
          {{ l.openPrior }}
        </a>
      </div>
      <p class="text-foreground"><ProseText :text="revisionLink.reason" /></p>
      <p v-if="revisionLink.prior_suggested_action" class="text-muted-foreground">
        <span class="font-medium text-foreground">{{ l.priorAdvice }}:</span>
        {{ ' ' }}<ProseText :text="revisionLink.prior_suggested_action" />
      </p>
    </div>

    <div v-if="invariant" class="space-y-1.5 rounded-md border bg-muted/30 p-3">
      <div class="flex flex-wrap items-center gap-2">
        <span class="font-medium text-foreground">{{ l.invariant }}</span>
        <StatusBadge :value="invariant.verification_kind" />
        <span class="font-mono text-muted-foreground">{{ safeText(invariant.domain) }}</span>
      </div>
      <p class="text-foreground"><ProseText :text="invariant.invariant_statement" /></p>
      <p class="text-muted-foreground">
        <span class="font-medium text-foreground">{{ l.mismatch }}:</span>
        {{ ' ' }}<ProseText :text="invariant.observable_mismatch" />
      </p>
      <div v-if="invariant.invariant_sources.length" class="space-y-0.5">
        <span class="font-medium text-foreground">{{ l.sources }}:</span>
        <ul class="space-y-0.5">
          <li
            v-for="a in invariant.invariant_sources"
            :key="`${a.side}:${a.path}:${a.start_line}-${a.end_line}`"
          >
            <CodePlace :code="a" :links="links" />
          </li>
        </ul>
      </div>
      <p v-if="invariant.focused_test" class="text-muted-foreground">
        <span class="font-medium text-foreground">{{ l.focusedTest }}:</span>
        {{ ' ' }}<span class="font-mono">{{ safeText(invariant.focused_test.name) }}</span>
      </p>
    </div>

    <div
      v-if="keptCheck"
      class="flex flex-wrap items-center gap-2 rounded-md border bg-muted/30 px-3 py-2"
    >
      <span class="font-medium text-foreground">{{ l.keptCheck }}</span>
      <span class="font-mono text-muted-foreground">{{ keptCheck.check_id.slice(0, 8) }}</span>
      <span v-if="keptCheck.source_change_number" class="text-muted-foreground tabular-nums">
        PR #{{ keptCheck.source_change_number }}
      </span>
      <span class="font-mono text-muted-foreground">
        {{ hex(keptCheck.source_head_oid).slice(0, 7) }}
      </span>
    </div>
  </div>
</template>
