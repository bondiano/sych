<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import {
  FindingProvenanceBlocks,
  ProseText,
  safeText,
  strings,
  type AnyCodeLinks,
  type Lang,
} from '@/modules/Runs'
import { StatusBadge } from '@/modules/Ui'

const props = defineProps<{
  gaps: Schemas['ReportGaps']
  links?: AnyCodeLinks
  language?: Lang
}>()

const lang = computed<Lang>(() => props.language ?? 'en')
const t = computed(() => strings(lang.value))

const sectionLabel = computed(() => (lang.value === 'ru' ? 'НЕ ПРОВЕРЕНО' : 'UNCHECKED'))

const sortedUnknowns = computed(() =>
  [...props.gaps.unknown_obligations].sort((a, b) => Number(b.required) - Number(a.required)),
)
const hiddenPaths = computed(() =>
  props.gaps.paths.filter((p) => p.reason === 'GENERATED_IN_CHANGE'),
)
const otherPaths = computed(() =>
  props.gaps.paths.filter((p) => p.reason !== 'GENERATED_IN_CHANGE'),
)
const hasAnyGap = computed(
  () =>
    props.gaps.unknown_obligations.length +
      props.gaps.paths.length +
      props.gaps.open_questions.length +
      props.gaps.unresolved_candidates.length >
    0,
)
</script>

<template>
  <section
    v-if="hasAnyGap"
    id="coverage-gaps"
    class="gaps-section"
    aria-labelledby="coverage-gaps-heading"
  >
    <p class="report-kicker">04 / {{ sectionLabel }}</p>
    <h2 id="coverage-gaps-heading" class="report-heading">{{ t.gapsHeading }}</h2>

    <div class="gaps-body">
      <section v-if="sortedUnknowns.length" class="gap-group" aria-labelledby="gap-unknowns">
        <h3 id="gap-unknowns" class="gap-group-title">
          {{ t.unknownObligations }}
          <span class="gap-count">({{ sortedUnknowns.length }})</span>
        </h3>
        <ol class="gap-list">
          <li v-for="u in sortedUnknowns" :key="u.id">
            <div class="gap-line">
              <span class="gap-rule">{{ safeText(u.rule_id) }}</span>
              <span v-if="u.required" class="gap-required">{{ t.requiredTag }}</span>
            </div>
            <p class="gap-question"><ProseText :text="u.question" /></p>
            <p class="gap-evidence">
              <span class="gap-code">{{ safeText(u.reason_code) }}</span>:
              <ProseText :text="u.next_evidence_needed" />
            </p>
          </li>
        </ol>
      </section>

      <section
        v-if="hiddenPaths.length || otherPaths.length"
        class="gap-group"
        aria-labelledby="gap-paths"
      >
        <h3 id="gap-paths" class="gap-group-title">
          {{ t.unreviewedPaths }}
          <span class="gap-count">({{ hiddenPaths.length + otherPaths.length }})</span>
        </h3>
        <ul class="gap-paths">
          <li v-for="g in hiddenPaths" :key="`hidden-${g.path}`">
            <p class="gap-line">
              <span class="gap-required">{{ t.hiddenInChange }}</span>
              <span class="gap-path">{{ safeText(g.path) }}</span>
            </p>
            <p class="gap-note">{{ t.hiddenInChangeNote }}</p>
          </li>
          <li v-for="g in otherPaths" :key="`${g.path}-${g.reason}`">
            <p class="gap-line">
              <span class="gap-path">{{ safeText(g.path) }}</span>
              <span class="gap-note">{{ safeText(g.reason) }}</span>
            </p>
          </li>
        </ul>
      </section>

      <section v-if="gaps.open_questions.length" class="gap-group" aria-labelledby="gap-questions">
        <h3 id="gap-questions" class="gap-group-title">
          {{ t.openQuestions }}
          <span class="gap-count">({{ gaps.open_questions.length }})</span>
        </h3>
        <ul class="gap-questions">
          <li v-for="q in gaps.open_questions" :key="q">
            <ProseText :text="q" />
          </li>
        </ul>
      </section>

      <section
        v-if="gaps.unresolved_candidates.length"
        class="gap-group"
        aria-labelledby="gap-candidates"
      >
        <h3 id="gap-candidates" class="gap-group-title">
          {{ t.unresolvedCandidates }}
          <span class="gap-count">({{ gaps.unresolved_candidates.length }})</span>
        </h3>
        <ul class="gap-candidates">
          <li v-for="c in gaps.unresolved_candidates" :key="c.id">
            <div class="gap-line">
              <StatusBadge :value="c.verification_status" />
              <span class="gap-code">{{ c.id.slice(0, 8) }}</span>
            </div>
            <FindingProvenanceBlocks
              v-if="c.invariant"
              :invariant="c.invariant"
              :links="links"
              :language="lang"
              class="mt-2"
            />
            <p v-for="lim in c.limitations" :key="lim" class="gap-note">
              <ProseText :text="lim" />
            </p>
          </li>
        </ul>
      </section>
    </div>
  </section>
</template>

<style scoped>
.gaps-section {
  border-inline-start: 3px solid var(--accent);
  padding: clamp(1rem, 2.5vw, 1.5rem);
  background: var(--secondary);
}

.gaps-body {
  margin-block-start: 1.5rem;
}

.gap-group + .gap-group {
  margin-block-start: 2rem;
  padding-block-start: 1.25rem;
  border-block-start: 1px solid var(--border);
}

.gap-group-title {
  display: flex;
  align-items: baseline;
  gap: 0.5rem;
  font: 650 0.75rem/1.5 var(--font-mono);
  letter-spacing: 0.08em;
  text-transform: uppercase;
}

.gap-count {
  color: var(--muted-foreground);
  letter-spacing: 0;
}

.gap-list > li,
.gap-paths > li,
.gap-candidates > li {
  padding-block: 0.9rem;
  border-block-start: 1px solid var(--border);
}

.gap-list > li:first-child,
.gap-paths > li:first-child,
.gap-candidates > li:first-child {
  border-block-start: 0;
}

.gap-line {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.5rem;
}

.gap-rule {
  font: 600 0.8rem/1.5 var(--font-mono);
}

.gap-required {
  font: 500 0.7rem/1.5 var(--font-mono);
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--muted-foreground);
}

.gap-question {
  margin-block-start: 0.35rem;
  font-size: 1.05rem;
  line-height: 1.5;
}

.gap-evidence,
.gap-note {
  margin-block-start: 0.35rem;
  color: var(--muted-foreground);
  font-size: 0.9rem;
}

.gap-code,
.gap-path {
  font-family: var(--font-mono);
  font-size: 0.8rem;
  overflow-wrap: anywhere;
}

.gap-code {
  color: var(--foreground);
}

.gap-questions li {
  padding-block: 0.35rem;
  color: var(--muted-foreground);
}

@media print {
  .gaps-section {
    padding: 0 0 0 0.75rem;
    background: none;
  }

  .gap-list > li,
  .gap-paths > li,
  .gap-candidates > li {
    break-inside: avoid;
  }
}
</style>
