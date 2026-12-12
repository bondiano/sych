<script setup lang="ts">
import { computed } from 'vue'

import { formatMicroUsd } from '@/common/utilities/formatMicroUsd'
import type { Schemas } from '@/modules/Api'
import {
  categoryLabel,
  hex,
  ProseText,
  safeHttpUrl,
  safeText,
  strings,
  verdictFromFindings,
  type Lang,
} from '@/modules/Runs'

import { leadCopy } from './leadCopy'
import ReportRouting from './ReportRouting.vue'

const props = defineProps<{
  view: Schemas['ReportView']
}>()

const lang = computed<Lang>(() => props.view.header.language ?? 'en')
const t = computed(() => strings(lang.value))
const c = computed(() => leadCopy(lang.value))
const snapshot = computed(() => props.view.header.snapshot ?? null)
const project = computed(() => snapshot.value?.project != null)
const projectPaths = computed(() => (snapshot.value?.project?.paths ?? []).map(safeText).join(', '))
const remoteTarget = computed(() => props.view.header.target ?? null)
const routing = computed(() => props.view.header.routing ?? null)
const targetHref = computed(() =>
  remoteTarget.value ? safeHttpUrl(remoteTarget.value.url) : undefined,
)

const gitlab = computed(() => remoteTarget.value?.provider === 'gitlab')
const pullStatusLabel = computed(() => {
  const status = remoteTarget.value?.pull_request_status
  if (status === 'CLOSED') {
    return gitlab.value ? t.value.closedMergeRequest : t.value.closedPullRequest
  }

  if (status === 'MERGED') {
    return gitlab.value ? t.value.mergedMergeRequest : t.value.mergedPullRequest
  }

  if (status === 'OPEN') {
    return gitlab.value ? t.value.openMergeRequest : t.value.openPullRequest
  }

  return undefined
})
/** `owner/repo#7` on GitHub, `group/project!7` on GitLab, where `#7` names an issue. */
const requestRef = computed(() => {
  const target = remoteTarget.value
  if (!target?.pull_request) {
    return undefined
  }

  return `${safeText(target.repository)}${gitlab.value ? '!' : '#'}${target.pull_request}`
})

const openFindings = computed(() => props.view.findings.filter((f) => f.lifecycle === 'OPEN'))
const verdict = computed(() =>
  verdictFromFindings(openFindings.value, props.view.header.coverage, lang.value),
)
const leadFinding = computed(() => openFindings.value.find((finding) => finding.category !== 'NIT'))

const requiredOpen = computed(() =>
  props.view.gaps.unknown_obligations.filter((gap) => gap.required),
)
const hasGaps = computed(
  () =>
    props.view.gaps.unknown_obligations.length > 0 ||
    props.view.gaps.paths.length > 0 ||
    props.view.gaps.open_questions.length > 0 ||
    props.view.gaps.unresolved_candidates.length > 0,
)

const headKindLabel = computed(() => {
  const kind = snapshot.value?.head_kind
  if (kind === 'STAGED') {
    return t.value.stagedHead
  }

  if (kind === 'WORKTREE') {
    return t.value.worktreeHead
  }

  return undefined
})

const recommendationLabel = computed(() => {
  const labels: Record<Schemas['Recommendation'], string> = {
    ATTENTION_REQUIRED: lang.value === 'ru' ? 'Требует внимания' : 'Attention required',
    NEEDS_EVIDENCE: lang.value === 'ru' ? 'Нужны доказательства' : 'Evidence needed',
    NO_BLOCKING_FINDINGS_IN_SCOPE:
      lang.value === 'ru' ? 'Блокирующих замечаний нет' : 'No blocking findings',
  }
  return labels[props.view.header.recommendation]
})

const executionNote = computed(() => {
  switch (props.view.header.execution_outcome) {
    case 'LIMIT_REACHED':
      return t.value.limitReached
    case 'RETRIES_EXHAUSTED':
      return c.value.retriesExhausted
    case 'INPUT_UNAVAILABLE':
      return c.value.inputUnavailable
    default:
      return ''
  }
})

const numberFmt = computed(() => new Intl.NumberFormat(lang.value === 'ru' ? 'ru-RU' : 'en-US'))

function shortHash(oid: string): string {
  return hex(oid).slice(0, 12)
}

const factsLine = computed(() => {
  const facts: string[] = []
  const snap = snapshot.value
  if (!snap) {
    return ''
  }

  if (project.value) facts.push(c.value.projectReview)
  if (snap.head_ref) facts.push(safeText(snap.head_ref))
  if (snap.target_ref && !project.value) facts.push(safeText(snap.target_ref))
  facts.push(`HEAD ${shortHash(snap.head)}`)
  if (headKindLabel.value) facts.push(headKindLabel.value)
  return facts.filter(Boolean).join('   /   ')
})

const reportDate = computed(() => {
  const value = props.view.header.created_at
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) {
    return value
  }

  return new Intl.DateTimeFormat(lang.value === 'ru' ? 'ru-RU' : 'en-GB', {
    day: '2-digit',
    month: 'short',
    year: 'numeric',
  })
    .formatToParts(date)
    .filter((part) => part.type === 'day' || part.type === 'month' || part.type === 'year')
    .map((part) => part.value.replace(/\.$/, ''))
    .join(' ')
})

const mastheadMeta = computed(() =>
  [
    c.value.localReport,
    reportDate.value,
    `${t.value.revision} ${props.view.header.review_revision}`,
  ]
    .filter(Boolean)
    .join('   /   '),
)

const costText = computed(() => {
  const cost = props.view.header.usage.cost
  return `${formatMicroUsd(cost.known)} ${t.value.costKnown}`
})

const adapters = computed(() => props.view.header.provenance.model_adapters.map(safeText))
</script>

<template>
  <header class="report-lead" data-section="lead">
    <div class="lead-masthead">
      <div class="lead-brand">
        <span class="lead-owl" aria-hidden="true"></span>
        <span class="lead-wordmark">Sych</span>
        <span class="lead-divider" aria-hidden="true"></span>
        <span class="lead-doc">{{ t.reportTitle }}</span>
      </div>
      <p class="lead-masthead-meta">{{ mastheadMeta }}</p>
    </div>
    <div class="lead-rule" aria-hidden="true"></div>

    <div class="lead-hero">
      <div class="lead-verdict">
        <p class="report-kicker lead-kicker">01 / {{ c.verdict }}: {{ recommendationLabel }}</p>
        <h1 class="lead-headline" data-label="verdict">
          <ProseText v-if="leadFinding" :text="leadFinding.title" />
          <template v-else>{{ verdict.title }}</template>
        </h1>

        <p v-if="leadFinding" class="lead-summary">{{ verdict.title }}</p>
        <p class="lead-recommendation">
          <span class="lead-label">{{ c.recommendation }}</span>
          {{ c.recommendationText[view.header.recommendation] }}
        </p>
        <p v-if="executionNote" class="lead-note">{{ executionNote }}</p>
        <ReportRouting v-if="routing" :routing="routing" :lang="lang" variant="banner" />
        <p v-if="!snapshot" class="lead-note">{{ t.snapshotExpired }}</p>

        <ul
          v-if="view.header.counts.length"
          class="lead-counts"
          :aria-label="lang === 'ru' ? 'Состав замечаний' : 'Finding mix'"
        >
          <li v-for="count in view.header.counts" :key="`${count.severity}:${count.category}`">
            <span class="lead-count-value">{{ count.count }}</span>
            <span>{{ c.severity[count.severity] }}</span>
            <span class="lead-count-category">{{ categoryLabel(count.category, lang) }}</span>
          </li>
        </ul>

        <p v-if="factsLine || remoteTarget" class="lead-facts">
          <template v-if="factsLine">{{ factsLine }}</template>
          <template v-if="remoteTarget">
            <template v-if="factsLine"> / </template>
            <a
              v-if="targetHref"
              :href="targetHref"
              target="_blank"
              rel="noopener noreferrer"
              class="underline decoration-muted-foreground/40 underline-offset-2 hover:decoration-current"
              >{{ requestRef ?? safeText(remoteTarget.url) }}</a
            >
            <template v-else>{{ requestRef ?? safeText(remoteTarget.url) }}</template>
            <template v-if="pullStatusLabel"> / {{ pullStatusLabel }}</template>
            <template v-if="remoteTarget.fork"> / {{ t.forkHead }}</template>
          </template>
        </p>
      </div>

      <aside class="lead-coverage" data-label="coverage" aria-labelledby="report-coverage-title">
        <p id="report-coverage-title" class="lead-coverage-title">
          {{ lang === 'ru' ? 'Покрытие ревью' : 'Review coverage' }}
        </p>
        <p class="lead-coverage-value">{{ c.coverage[view.header.coverage] }}</p>

        <div class="lead-coverage-rule" aria-hidden="true"></div>

        <template v-if="requiredOpen.length">
          <div class="lead-coverage-count">
            <span class="lead-coverage-number">{{
              String(requiredOpen.length).padStart(2, '0')
            }}</span>
            <span class="lead-coverage-caption">{{
              lang === 'ru'
                ? 'Обязательные проверки без результата'
                : 'Required checks without a result'
            }}</span>
          </div>
          <p v-if="requiredOpen[0]" class="lead-coverage-question">
            <ProseText :text="requiredOpen[0].question" />
          </p>
        </template>
        <p v-else-if="hasGaps" class="lead-coverage-question">{{ c.noRequiredOpen }}</p>

        <a v-if="hasGaps" class="lead-coverage-link" href="#coverage-gaps">
          {{ t.gapsHeading }} <span aria-hidden="true">↓</span>
        </a>
        <p v-else class="lead-coverage-ok">{{ verdict.coverage }}</p>
      </aside>
    </div>

    <details class="run-details">
      <summary class="font-mono text-xs text-muted-foreground">
        {{ lang === 'ru' ? 'Параметры запуска' : 'Run details' }}
      </summary>
      <dl class="lead-data" :aria-label="lang === 'ru' ? 'Данные прогона' : 'Run data'">
        <template v-if="snapshot">
          <div>
            <dt>{{ t.target }}</dt>
            <dd class="lead-mono">
              <template v-if="snapshot.target_ref">
                {{ safeText(snapshot.target_ref) }} · {{ shortHash(snapshot.target_tip) }}
              </template>
              <template v-else>—</template>
            </dd>
          </div>
          <div v-if="snapshot.head_ref">
            <dt>{{ t.branch }}</dt>
            <dd class="lead-mono">{{ safeText(snapshot.head_ref) }}</dd>
          </div>
          <div v-if="project">
            <dt>{{ c.projectScope }}</dt>
            <dd>{{ `${projectPaths || c.wholeHead}; ${c.changeRulesOff}` }}</dd>
          </div>
          <div v-else>
            <dt>{{ t.diffBase }}</dt>
            <dd class="lead-mono">{{ shortHash(snapshot.diff_base) }}</dd>
          </div>
          <div>
            <dt>{{ t.head }}</dt>
            <dd class="lead-mono">{{ shortHash(snapshot.head) }}</dd>
          </div>
        </template>
        <div v-else>
          <dt>{{ t.head }}</dt>
          <dd>{{ t.snapshotExpired }}</dd>
        </div>

        <div v-if="headKindLabel">
          <dt>{{ c.headSource }}</dt>
          <dd>{{ headKindLabel }}</dd>
        </div>
        <div>
          <dt>{{ c.status }}</dt>
          <dd>{{ c.execution[view.header.execution_outcome] }}</dd>
        </div>
        <ReportRouting v-if="routing" :routing="routing" :lang="lang" variant="details" />
        <div>
          <dt>{{ t.modelCalls }}</dt>
          <dd class="tabular-nums">
            {{ view.header.usage.model_attempts }}
            <template v-if="view.header.usage.reused_calls">
              (+{{ view.header.usage.reused_calls }} {{ t.reusedCalls }},
              {{ formatMicroUsd(view.header.usage.saved ?? 0) }} {{ t.notSpent }})
            </template>
          </dd>
        </div>
        <div>
          <dt>{{ t.tokensInOut }}</dt>
          <dd class="tabular-nums">
            {{ numberFmt.format(view.header.usage.input_tokens) }} /
            {{ numberFmt.format(view.header.usage.output_tokens) }}
          </dd>
        </div>
        <div>
          <dt>{{ c.cost }}</dt>
          <dd class="tabular-nums">
            {{ costText }}
            <template v-if="view.header.usage.cost.unknown_cost_attempts">
              (+{{ view.header.usage.cost.unknown_cost_attempts }} {{ t.unknownCostCalls }})
            </template>
          </dd>
        </div>
        <div>
          <dt>{{ t.engine }}</dt>
          <dd class="lead-mono">
            {{ safeText(view.header.provenance.engine_version) }}
            <template v-if="adapters.length">· {{ adapters.join(', ') }}</template>
          </dd>
        </div>
        <div>
          <dt>{{ c.run }}</dt>
          <dd class="lead-mono">
            {{ view.header.run_id.slice(0, 8) }} · {{ t.revision }}
            {{ view.header.review_revision }}
          </dd>
        </div>
      </dl>
    </details>
  </header>
</template>

<style scoped>
.run-details {
  margin-block-start: 1rem;
}
.run-details summary {
  cursor: pointer;
  width: fit-content;
  padding-block: 0.5rem;
}

.report-lead {
  padding-block-start: clamp(0.25rem, 1vw, 0.75rem);
}

.lead-masthead {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.75rem 1.5rem;
}

.lead-brand {
  display: flex;
  align-items: center;
  gap: 0.75rem;
  min-width: 0;
}

.lead-owl {
  flex: none;
  width: 2.5rem;
  height: 2.5rem;
  background-image: url('../../../docs/brand/icon-transparent-48.png?inline');
  background-position: center;
  background-repeat: no-repeat;
  background-size: contain;
}

.lead-wordmark {
  font: 700 2rem/1 var(--font-sans);
  letter-spacing: -0.045em;
}

.lead-divider {
  flex: none;
  width: 1px;
  height: 1.75rem;
  background: var(--border);
}

.lead-doc {
  font: 650 0.75rem/1.5 var(--font-mono);
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--muted-foreground);
}

.lead-masthead-meta {
  margin-inline-start: auto;
  font: 550 0.75rem/1.6 var(--font-mono);
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--muted-foreground);
  text-align: end;
  white-space: pre-wrap;
}

.lead-rule {
  height: 1px;
  margin-block-start: 1rem;
  background: var(--foreground);
}

.lead-hero {
  display: grid;
  grid-template-columns: minmax(0, 1fr) clamp(17rem, 25vw, 21.5rem);
  gap: clamp(1.5rem, 4vw, 4rem);
  align-items: start;
  padding-block-start: clamp(1.5rem, 3vw, 2.5rem);
}

.lead-kicker {
  color: var(--muted-foreground);
}

.lead-headline {
  max-width: 24ch;
  margin-block-start: 1rem;
  font: 500 clamp(2.35rem, 5vw, 4.25rem) / 1.03 var(--report-display);
  letter-spacing: -0.035em;
  text-wrap: balance;
}

.lead-summary {
  margin-block-start: clamp(1.25rem, 2.5vw, 1.75rem);
  font: 400 1.375rem/1.45 var(--font-sans);
}

.lead-recommendation {
  margin-block-start: 0.75rem;
  font: 400 0.95rem/1.55 var(--font-sans);
  color: var(--muted-foreground);
}

.lead-label {
  display: block;
  font: 650 0.7rem/1.6 var(--font-mono);
  letter-spacing: 0.08em;
  text-transform: uppercase;
}

.lead-note {
  margin-block-start: 1rem;
  padding-inline-start: 0.8rem;
  border-inline-start: 3px solid var(--accent);
  font-size: 0.9rem;
  line-height: 1.5;
}

.lead-counts {
  display: flex;
  flex-wrap: wrap;
  gap: 0.35rem 1.4rem;
  margin-block-start: clamp(1.25rem, 2.5vw, 1.75rem);
  padding-block: 0.6rem;
  border-block: 1px solid var(--border);
  font: 550 0.7rem/1.5 var(--font-mono);
  letter-spacing: 0.05em;
  text-transform: uppercase;
  color: var(--muted-foreground);
}

.lead-counts li {
  display: inline-flex;
  align-items: baseline;
  gap: 0.4rem;
}

.lead-count-value {
  font: 600 1rem/1 var(--report-display);
  color: var(--foreground);
  letter-spacing: 0;
}

.lead-count-category {
  color: var(--foreground);
  text-transform: none;
  letter-spacing: 0;
}

.lead-facts {
  margin-block-start: 1rem;
  font: 550 0.8rem/1.7 var(--font-mono);
  letter-spacing: 0.02em;
  color: var(--muted-foreground);
  white-space: pre-wrap;
}

.lead-coverage {
  display: flex;
  flex-direction: column;
  padding: clamp(1.1rem, 2.2vw, 1.5rem);
  background: var(--accent);
  color: var(--accent-foreground);
}

.lead-coverage-title {
  font: 550 0.8rem/1.5 var(--font-mono);
  letter-spacing: 0.08em;
  text-transform: uppercase;
}

.lead-coverage-value {
  margin-block-start: 0.35rem;
  font: 600 clamp(2.1rem, 3.5vw, 2.6rem) / 1.05 var(--report-display);
  letter-spacing: -0.02em;
}

.lead-coverage-status {
  margin-block-start: 0.25rem;
  font: 500 0.85rem/1.4 var(--font-sans);
}

.lead-coverage-rule {
  height: 1px;
  margin-block: 0.9rem;
  background: #85712f;
}

.lead-coverage-count {
  display: flex;
  align-items: baseline;
  gap: 0.8rem;
}

.lead-coverage-number {
  font: 600 3rem/0.9 var(--report-display);
  letter-spacing: -0.04em;
}

.lead-coverage-caption {
  max-width: 13rem;
  font: 550 0.85rem/1.35 var(--font-sans);
}

.lead-coverage :deep(code) {
  background: rgb(36 29 12 / 14%);
  color: inherit;
}

.lead-coverage-question {
  margin-block-start: 0.9rem;
  font: 400 0.95rem/1.45 var(--font-sans);
}

.lead-coverage-link {
  align-self: flex-start;
  margin-block-start: 1rem;
  font: 650 0.9rem/1.4 var(--font-sans);
  text-decoration: underline;
  text-decoration-thickness: 1px;
  text-underline-offset: 0.18em;
}

.lead-coverage-ok {
  margin-block-start: 0.9rem;
  font: 400 0.9rem/1.45 var(--font-sans);
}

.lead-data {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(10rem, 1fr));
  gap: 0.75rem 1.5rem;
  margin-block-start: clamp(1.75rem, 4vw, 3rem);
  padding-block: 0.9rem;
  border-block: 1px solid var(--border);
  font-size: 0.8rem;
}

.lead-data dt {
  font: 650 0.65rem/1.5 var(--font-mono);
  letter-spacing: 0.07em;
  text-transform: uppercase;
  color: var(--muted-foreground);
}

.lead-data dd {
  margin: 0;
  line-height: 1.45;
}

.lead-mono {
  font-family: var(--font-mono);
  overflow-wrap: anywhere;
}

@media (max-width: 52rem) {
  .lead-hero {
    grid-template-columns: minmax(0, 1fr);
  }

  .lead-headline {
    max-width: none;
  }

  .lead-masthead-meta {
    width: 100%;
    margin-inline-start: 0;
    text-align: start;
  }
}

@media (max-width: 32rem) {
  .lead-owl {
    width: 2rem;
    height: 2rem;
  }

  .lead-wordmark {
    font-size: 1.55rem;
  }

  .lead-divider {
    height: 1.3rem;
  }

  .lead-doc {
    font-size: 0.65rem;
  }

  .lead-headline {
    font-size: 2.3rem;
  }

  .lead-summary {
    font-size: 1.15rem;
  }

  .lead-count-value {
    font-size: 0.95rem;
  }
}

@media print {
  .report-lead {
    padding-block-start: 0;
  }

  .lead-owl {
    width: 2rem;
    height: 2rem;
    print-color-adjust: exact;
    -webkit-print-color-adjust: exact;
  }

  .lead-wordmark {
    font-size: 1.55rem;
  }

  .lead-masthead-meta {
    font-size: 8pt;
  }

  .lead-hero {
    grid-template-columns: minmax(0, 1fr) 15rem;
    gap: 1.25rem;
    padding-block-start: 0.6rem;
  }

  .lead-headline {
    font-size: 24pt;
    line-height: 1.05;
  }

  .lead-summary {
    margin-block-start: 0.6rem;
    font-size: 12pt;
  }

  .lead-coverage {
    padding: 0.55rem 0 0 0.75rem;
    background: none;
    border-block-start: 3px solid var(--accent);
    border-inline-start: 1px solid var(--border);
  }

  .lead-coverage-value {
    font-size: 20pt;
  }

  .lead-coverage-number {
    font-size: 22pt;
  }

  .lead-counts {
    margin-block-start: 0.6rem;
    padding-block: 0.3rem;
  }

  .lead-data {
    margin-block-start: 1rem;
    padding-block: 0.5rem;
    gap: 0.5rem 1rem;
    font-size: 8pt;
    break-inside: avoid;
  }

  .lead-data dt {
    font-size: 7pt;
  }
}
</style>
