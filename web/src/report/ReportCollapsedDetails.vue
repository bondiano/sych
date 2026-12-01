<script setup lang="ts">
import { ChevronRight } from '@lucide/vue'
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'

import type { Schemas } from '@/modules/Api'
import {
  CodePlace,
  ProseText,
  RunScope,
  safeText,
  strings,
  type AnyCodeLinks,
  type Lang,
} from '@/modules/Runs'
import {
  StatusBadge,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/modules/Ui'

const props = defineProps<{
  view: Schemas['ReportView']
  links?: AnyCodeLinks
  language?: Lang
}>()

const lang = computed<Lang>(() => props.language ?? props.view.header.language ?? 'en')
const t = computed(() => strings(lang.value))

const sectionLabel = computed(() =>
  lang.value === 'ru' ? 'МАТЕРИАЛЫ ПРОВЕРКИ' : 'REVIEW MATERIALS',
)

const labels = computed(() =>
  lang.value === 'ru'
    ? {
        heading: 'Источники и границы',
        status: 'Статус',
        rule: 'Правило',
        question: 'Вопрос',
        details: 'Детали',
        snapshot: 'Снимок',
        engineDefaults: 'настройки движка',
      }
    : {
        heading: 'Sources and limits',
        status: 'Status',
        rule: 'Rule',
        question: 'Question',
        details: 'Details',
        snapshot: 'Snapshot',
        engineDefaults: 'engine defaults',
      },
)

const policySourceLabel = computed(() => {
  const src = props.view.policy?.snapshot.source
  if (!src) {
    return ''
  }

  if (src.kind === 'engine_defaults') {
    return labels.value.engineDefaults
  }

  return `${safeText(src.ref_name)} @ ${safeText(src.commit).slice(0, 17)}`
})

const sortedObligations = computed(() =>
  [...(props.view.obligations ?? [])].sort(
    (a, b) =>
      Number(b.status === 'UNKNOWN') - Number(a.status === 'UNKNOWN') ||
      Number(b.required) - Number(a.required),
  ),
)

const section = ref<HTMLElement | null>(null)
let printOpenState: boolean[] | null = null

const hasMaterials = computed(
  () =>
    Boolean(props.view.policy) ||
    sortedObligations.value.length > 0 ||
    Boolean(props.view.evidence?.length) ||
    props.view.header.scope.units.length > 0,
)

function showMaterialsForPrint() {
  if (printOpenState) {
    return
  }

  const materials = section.value?.querySelectorAll<HTMLDetailsElement>('details.material')
  if (!materials?.length) {
    return
  }

  printOpenState = Array.from(materials, (material) => material.open)
  materials.forEach((material) => {
    material.open = true
  })
}

function restoreMaterialsAfterPrint() {
  if (!printOpenState) {
    return
  }

  const materials = section.value?.querySelectorAll<HTMLDetailsElement>('details.material')
  materials?.forEach((material, index) => {
    material.open = printOpenState?.[index] ?? false
  })
  printOpenState = null
}

onMounted(() => {
  window.addEventListener('beforeprint', showMaterialsForPrint)
  window.addEventListener('afterprint', restoreMaterialsAfterPrint)
})

onBeforeUnmount(() => {
  window.removeEventListener('beforeprint', showMaterialsForPrint)
  window.removeEventListener('afterprint', restoreMaterialsAfterPrint)
})
</script>

<template>
  <section
    v-if="hasMaterials"
    ref="section"
    class="materials-section"
    aria-labelledby="materials-heading"
  >
    <p class="report-kicker">06 / {{ sectionLabel }}</p>
    <h2 id="materials-heading" class="report-heading">{{ labels.heading }}</h2>

    <div class="materials-list">
      <details v-if="view.policy" class="material">
        <summary class="material-summary">
          <ChevronRight aria-hidden="true" class="material-chevron" />
          <span class="material-title">{{ t.policyHeading }}</span>
        </summary>
        <div class="material-body">
          <dl class="material-facts">
            <div>
              <dt>{{ t.policySource }}</dt>
              <dd>{{ policySourceLabel }}</dd>
            </div>
            <div>
              <dt>{{ labels.snapshot }}</dt>
              <dd>{{ view.policy.snapshot.id }}</dd>
            </div>
          </dl>

          <ul v-if="view.policy.provenance.length" class="material-provenance">
            <li v-for="(p, idx) in view.policy.provenance" :key="idx">
              <span class="material-code">{{ safeText(p.layer) }}</span>:
              {{ safeText(p.origin) }}
              <span v-if="p.sha256">({{ p.sha256.slice(0, 19) }})</span>
            </li>
          </ul>

          <div
            v-if="
              view.policy.proposed_files?.length ||
              view.policy.proposed_rules?.length ||
              view.policy.head_errors?.length
            "
          >
            <p class="material-label">{{ t.policyProposed }}</p>
            <ul class="material-proposed">
              <li v-for="f in view.policy.proposed_files" :key="f">{{ safeText(f) }}</li>
              <li v-for="r in view.policy.proposed_rules" :key="r">{{ safeText(r) }}</li>
              <li v-for="e in view.policy.head_errors" :key="e" class="material-error">
                {{ safeText(e) }}
              </li>
            </ul>
          </div>
        </div>
      </details>

      <details v-if="sortedObligations.length" class="material">
        <summary class="material-summary">
          <ChevronRight aria-hidden="true" class="material-chevron" />
          <span class="material-title">{{ t.obligationsHeading }}</span>
          <span class="material-count">{{ sortedObligations.length }}</span>
        </summary>
        <div class="material-body">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{{ labels.status }}</TableHead>
                <TableHead>{{ labels.rule }}</TableHead>
                <TableHead>{{ labels.question }}</TableHead>
                <TableHead>{{ labels.details }}</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              <TableRow v-for="o in sortedObligations" :key="o.id">
                <TableCell><StatusBadge :value="o.status" /></TableCell>
                <TableCell class="font-mono text-xs">
                  {{ safeText(o.rule_id) }} v{{ o.rule_version }}
                  <span v-if="o.required" class="material-muted"> ({{ t.requiredTag }}) </span>
                </TableCell>
                <TableCell class="max-w-md whitespace-normal">
                  <ProseText :text="o.question" />
                </TableCell>
                <TableCell class="max-w-sm text-xs whitespace-normal text-muted-foreground">
                  <template v-if="o.status === 'UNKNOWN'">
                    {{ safeText(o.reason_code) }}: <ProseText :text="o.next_evidence_needed" />
                  </template>
                  <template v-else-if="o.status === 'NOT_APPLICABLE'">
                    <ProseText :text="o.basis" />
                  </template>
                  <template v-else>
                    <ProseText :text="o.acceptance_criterion" />
                  </template>
                </TableCell>
              </TableRow>
            </TableBody>
          </Table>
        </div>
      </details>

      <details v-if="view.evidence?.length" class="material">
        <summary class="material-summary">
          <ChevronRight aria-hidden="true" class="material-chevron" />
          <span class="material-title">{{ t.evidenceHeading }}</span>
          <span class="material-count">{{ view.evidence.length }}</span>
        </summary>
        <div class="material-body">
          <ul class="material-evidence">
            <li v-for="ev in view.evidence" :key="ev.id">
              <div class="material-meta">
                <span class="material-code">{{ ev.id.slice(0, 8) }}</span>
                <StatusBadge :value="ev.kind" />
                <StatusBadge :value="ev.validity" />
                <StatusBadge :value="ev.completeness" />
                <span class="material-muted">
                  {{ safeText(ev.producer.name) }} {{ safeText(ev.producer.version) }}
                </span>
              </div>
              <ul v-if="ev.code_refs?.length" class="material-refs">
                <li
                  v-for="r in ev.code_refs"
                  :key="`${r.side}:${r.path}:${r.start_line}-${r.end_line}`"
                >
                  <CodePlace :code="r" :links="links" />
                </li>
              </ul>
              <p v-for="lim in ev.limitations" :key="lim" class="material-note">
                <ProseText :text="lim" />
              </p>
            </li>
          </ul>
        </div>
      </details>

      <details v-if="view.header.scope.units.length" class="material">
        <summary class="material-summary">
          <ChevronRight aria-hidden="true" class="material-chevron" />
          <span class="material-title">{{ t.scopeHeading }}</span>
          <span class="material-count">{{ view.header.scope.units.length }}</span>
        </summary>
        <div class="material-body">
          <RunScope :scope="view.header.scope" />
        </div>
      </details>
    </div>
  </section>
</template>

<style scoped>
.materials-section {
  border-block-start: 1px solid var(--border);
  padding-block-start: 1rem;
}

.materials-list {
  margin-block-start: 1.5rem;
  border-block-start: 1px solid var(--border);
}

.material {
  border-block-end: 1px solid var(--border);
}

.material-summary {
  display: flex;
  align-items: baseline;
  gap: 0.6rem;
  padding-block: 0.85rem;
  cursor: pointer;
  list-style: none;
}

.material-summary::-webkit-details-marker {
  display: none;
}

.material-title {
  font-size: 1.05rem;
  font-weight: 550;
  line-height: 1.4;
}

.material-chevron {
  width: 1rem;
  height: 1rem;
  flex: none;
  align-self: center;
  color: var(--muted-foreground);
  transition: transform 150ms ease;
}

.material[open] .material-chevron {
  transform: rotate(90deg);
}

.material-count {
  margin-inline-start: auto;
  font: 0.75rem/1.5 var(--font-mono);
  color: var(--muted-foreground);
  font-variant-numeric: tabular-nums;
}

.material-body {
  padding-block: 0.25rem 1.25rem;
}

.material-facts {
  display: grid;
  gap: 0.5rem 2rem;
  font-size: 0.85rem;
}

@media (min-width: 40rem) {
  .material-facts {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

.material-facts dt,
.material-label {
  font: 650 0.7rem/1.5 var(--font-mono);
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--muted-foreground);
}

.material-facts dd {
  margin-block-start: 0.15rem;
  font-family: var(--font-mono);
  font-size: 0.8rem;
  overflow-wrap: anywhere;
}

.material-provenance,
.material-proposed {
  margin-block-start: 0.9rem;
  font: 0.8rem/1.6 var(--font-mono);
  color: var(--muted-foreground);
}

.material-provenance li,
.material-proposed li {
  overflow-wrap: anywhere;
}

.material-proposed {
  margin-block-start: 0.35rem;
}

.material-label {
  margin-block-start: 0.9rem;
}

.material-code {
  font-family: var(--font-mono);
  font-size: 0.8rem;
  overflow-wrap: anywhere;
  color: var(--foreground);
}

.material-error {
  color: var(--destructive);
}

.material-muted {
  color: var(--muted-foreground);
}

.material-evidence > li {
  padding-block: 0.8rem;
  border-block-start: 1px solid var(--border);
}

.material-evidence > li:first-child {
  border-block-start: 0;
}

.material-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.5rem;
  font-size: 0.8rem;
}

.material-refs {
  margin-block-start: 0.4rem;
}

.material-note {
  margin-block-start: 0.35rem;
  color: var(--muted-foreground);
  font-size: 0.8rem;
}

@media print {
  .material-summary {
    break-after: avoid;
  }

  .material-chevron {
    display: none;
  }

  .material-body,
  .material:not([open]) > .material-body {
    display: block !important;
  }
}
</style>
