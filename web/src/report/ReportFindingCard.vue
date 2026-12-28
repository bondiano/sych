<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import {
  agentPrompt,
  categoryLabel,
  CodeExcerpt,
  CodePlace,
  CopyPrompt,
  DiffView,
  FindingProvenanceBlocks,
  ProseText,
  safeText,
  strings,
  type AnyCodeLinks,
  type Lang,
} from '@/modules/Runs'
import { StatusBadge, statusLabel } from '@/modules/Ui'

const props = defineProps<{
  finding: Schemas['ReportFinding']
  links?: AnyCodeLinks
  language?: Lang
}>()

const t = computed(() => strings(props.language))
const when = computed(() => props.finding.triggering_conditions.join('; '))
const explanationProse = computed(() => {
  const marker = '\n\n```text\n'
  const idx = props.finding.explanation.indexOf(marker)
  return idx >= 0 ? props.finding.explanation.slice(0, idx) : props.finding.explanation
})
const distinctRemediation = computed(() => {
  const rem = props.finding.remediation
  return rem && rem !== props.finding.suggested_action ? rem : undefined
})
const primaryPath = computed(() => props.finding.anchors[0]?.reference.path)
const diffAnchors = computed(() =>
  props.finding.anchors.flatMap((anchor) =>
    anchor.diff ? [{ reference: anchor.reference, diff: anchor.diff }] : [],
  ),
)
const pairedDiffs = computed(
  () => diffAnchors.value.length > 0 && Boolean(props.finding.suggested_patch),
)
const severityClass = computed(() => {
  switch (props.finding.severity) {
    case 'CRITICAL':
    case 'HIGH':
      return 'text-destructive'
    case 'MEDIUM':
      return 'text-amber-700 dark:text-amber-300'
    default:
      return 'text-muted-foreground'
  }
})
</script>

<template>
  <article
    :id="`finding-${finding.id}`"
    class="finding-card scroll-mt-6 space-y-5 p-5 sm:p-6 print:px-0 print:py-3"
  >
    <header class="finding-head space-y-3">
      <ul v-if="finding.anchors.length" class="finding-anchors space-y-0.5">
        <li
          v-for="a in finding.anchors"
          :key="`${a.reference.side}:${a.reference.path}:${a.reference.start_line}-${a.reference.end_line}`"
        >
          <CodePlace :code="a.reference" :links="links" />
        </li>
      </ul>
      <div v-if="finding.anchors.length" class="finding-rule" aria-hidden="true"></div>

      <div class="flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
        <p class="report-kicker flex flex-wrap items-center gap-x-1.5 gap-y-1">
          <span :class="severityClass">{{ statusLabel(finding.severity) }}</span>
          <span class="text-muted-foreground" aria-hidden="true">/</span>
          <span class="text-foreground/80">{{ categoryLabel(finding.category, language) }}</span>
          <template v-if="finding.rule_id">
            <span class="text-muted-foreground" aria-hidden="true">/</span>
            <span class="text-muted-foreground">{{ safeText(finding.rule_id) }}</span>
          </template>
        </p>
        <div class="flex items-center gap-2">
          <StatusBadge v-if="finding.history_status" :value="finding.history_status" />
          <StatusBadge v-if="finding.lifecycle !== 'OPEN'" :value="finding.lifecycle" />
        </div>
      </div>

      <h4 class="finding-title text-balance"><ProseText :text="finding.title" /></h4>
    </header>

    <div class="finding-body max-w-[72ch] space-y-4">
      <FindingProvenanceBlocks
        :revision-link="finding.revision_link"
        :invariant="finding.invariant"
        :kept-check="finding.kept_check"
        :links="links"
        :language="language"
      />
      <p class="whitespace-pre-line"><ProseText :text="explanationProse" /></p>

      <pre v-if="finding.picture" class="finding-picture">{{ safeText(finding.picture) }}</pre>

      <dl v-if="when || finding.consequence" class="grid gap-4 sm:grid-cols-2">
        <div v-if="when" class="space-y-1">
          <dt class="report-kicker text-muted-foreground">{{ t.when }}</dt>
          <dd><ProseText :text="when" /></dd>
        </div>
        <div v-if="finding.consequence" class="space-y-1">
          <dt class="report-kicker text-muted-foreground">{{ t.consequence }}</dt>
          <dd><ProseText :text="finding.consequence" /></dd>
        </div>
      </dl>

      <section v-if="finding.also?.length" class="space-y-2">
        <h5 class="report-kicker text-muted-foreground">{{ t.alsoOnLines }}</h5>
        <ul class="space-y-1.5">
          <li
            v-for="a in finding.also"
            :key="a.title"
            class="flex flex-wrap items-baseline gap-x-2 gap-y-1"
          >
            <StatusBadge :value="a.severity" />
            <span class="text-xs text-muted-foreground">{{
              categoryLabel(a.category, language)
            }}</span>
            <span><ProseText :text="a.title" /></span>
            <span v-if="a.consequence" class="text-muted-foreground">
              — <ProseText :text="a.consequence" />
            </span>
          </li>
        </ul>
      </section>

      <p v-if="finding.suggested_action" class="finding-line">
        <span class="report-kicker text-muted-foreground">{{ t.suggested }}</span>
        <ProseText :text="finding.suggested_action" />
      </p>
      <p v-if="distinctRemediation" class="finding-line">
        <span class="report-kicker text-muted-foreground">{{ t.remediation }}</span>
        <ProseText :text="distinctRemediation" />
      </p>
      <p v-if="finding.validation_expectation" class="finding-line">
        <span class="report-kicker text-muted-foreground">{{ t.toCheck }}</span>
        <ProseText :text="finding.validation_expectation" />
      </p>
    </div>

    <div v-if="finding.anchors.length" class="space-y-4">
      <div
        v-for="(anchor, idx) in finding.anchors"
        :key="`code-${idx}-${anchor.reference.path}-${anchor.reference.start_line}`"
      >
        <CodeExcerpt
          :reference="anchor.reference"
          :excerpt="anchor.excerpt"
          :links="links"
          :language="language"
        />
      </div>
    </div>

    <section
      v-if="diffAnchors.length || finding.suggested_patch || finding.fix_note"
      class="space-y-3"
    >
      <div
        v-if="diffAnchors.length || finding.suggested_patch"
        class="finding-compare grid gap-4"
        :class="pairedDiffs ? 'finding-compare--paired lg:grid-cols-2' : undefined"
      >
        <div v-if="diffAnchors.length" class="min-w-0 space-y-3">
          <DiffView
            v-for="(anchor, idx) in diffAnchors"
            :key="`diff-${idx}-${anchor.reference.path}-${anchor.reference.start_line}`"
            :diff="anchor.diff"
            :path="anchor.reference.path"
            :title="t.changeDiff"
            :language="language"
          />
        </div>
        <div v-if="finding.suggested_patch" class="min-w-0">
          <DiffView
            :diff="finding.suggested_patch"
            :path="primaryPath"
            :title="t.suggestedFix"
            :language="language"
          />
        </div>
      </div>
      <p v-if="finding.fix_note" class="text-xs leading-relaxed text-muted-foreground">
        <ProseText :text="finding.fix_note" />
      </p>
    </section>

    <ul v-if="finding.limitations?.length" class="finding-limits max-w-[72ch] space-y-1.5">
      <li v-for="l in finding.limitations" :key="l" class="text-muted-foreground">
        <span class="report-kicker text-foreground/80">{{ t.limitation }}</span>
        <ProseText :text="l" />
      </li>
    </ul>

    <footer class="finding-actions flex flex-wrap items-start gap-2 pt-1 print:hidden">
      <div class="finding-action finding-action--primary">
        <CopyPrompt
          :text="agentPrompt([finding], language)"
          :label="t.copyPromptOne"
          :language="language"
        />
      </div>
      <div v-if="finding.suggested_patch" class="finding-action">
        <CopyPrompt :text="finding.suggested_patch" :label="t.copyPatchOne" :language="language" />
      </div>
    </footer>
  </article>
</template>

<style scoped>
.finding-anchors :deep(a),
.finding-anchors :deep(span) {
  font-size: 0.8125rem;
}

.finding-rule {
  border-block-start: 1px solid var(--border);
}

.finding-title {
  font-family: var(--report-display);
  font-size: clamp(1.7rem, 2.5vw, 2.25rem);
  font-weight: 600;
  line-height: 1.15;
  letter-spacing: -0.02em;
}

.finding-body {
  font-size: 0.95rem;
  line-height: 1.65;
}

.finding-picture {
  overflow-x: auto;
  border: 1px solid var(--border);
  background: color-mix(in oklab, var(--muted) 55%, var(--card));
  padding: 0.75rem;
  font-family: var(--font-mono);
  font-size: 0.75rem;
  line-height: 1.5;
}

.finding-line .report-kicker {
  margin-inline-end: 0.25rem;
}

.finding-limits {
  font-size: 0.95rem;
  line-height: 1.6;
}

.finding-limits .report-kicker {
  margin-inline-end: 0.25rem;
}

.finding-action--primary :deep(button) {
  border-color: var(--foreground);
  background: var(--foreground);
  color: var(--background);
}

.finding-action--primary :deep(button:hover) {
  background: color-mix(in oklab, var(--foreground) 85%, var(--background));
}

/* A paired diff stays unified: two diffs already share the row, so each one cannot split again. */
@media (min-width: 64rem) {
  .finding-compare--paired :deep(.lg\:block) {
    display: none;
  }

  .finding-compare--paired :deep(.lg\:hidden) {
    display: block;
  }
}

@media (min-width: 40rem) {
  .finding-body,
  .finding-limits {
    font-size: 1rem;
  }
}

@media print {
  .finding-card {
    break-inside: auto;
  }

  .finding-title {
    font-size: 14pt;
  }

  .finding-body,
  .finding-limits {
    font-size: 10pt;
  }

  .finding-card :deep(.overflow-x-auto),
  .finding-picture {
    overflow: visible;
  }

  .finding-card :deep(td.whitespace-pre),
  .finding-card :deep(pre) {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
}
</style>
