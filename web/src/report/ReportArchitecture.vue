<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import {
  CodePlace,
  ProseText,
  safeText,
  strings,
  type AnyCodeLinks,
  type Lang,
} from '@/modules/Runs'
import { StatusBadge } from '@/modules/Ui'

const props = defineProps<{
  projects: Schemas['ArchitectureFacts'][]
  findings: Schemas['ReportFinding'][]
  links?: AnyCodeLinks
  language?: Lang
}>()

const lang = computed<Lang>(() => props.language ?? 'en')
const t = computed(() => strings(lang.value))

const sectionLabel = computed(() => (lang.value === 'ru' ? 'АРХИТЕКТУРА' : 'ARCHITECTURE'))

const standalonePictures = computed(() => {
  if (props.projects.length > 0) {
    return []
  }

  return props.findings.filter((f) => Boolean(f.picture))
})

const hasArchitecture = computed(
  () => props.projects.length > 0 || standalonePictures.value.length > 0,
)
</script>

<template>
  <section v-if="hasArchitecture" class="arch-section" aria-labelledby="architecture-heading">
    <p class="report-kicker">05 / {{ sectionLabel }}</p>
    <h2 id="architecture-heading" class="report-heading">{{ t.architectureHeading }}</h2>

    <div class="arch-body">
      <div v-if="projects.length" class="arch-projects">
        <article
          v-for="project in projects"
          :key="`${project.language}:${project.project}`"
          class="arch-project"
        >
          <header class="arch-project-head">
            <h3 class="arch-project-title">
              <span class="arch-language">{{ safeText(project.language) }}</span>
              <span class="arch-project-path">{{ safeText(project.project || '.') }}</span>
            </h3>
            <div class="arch-meta">
              <StatusBadge :value="project.status" />
              <span class="arch-muted">
                {{ project.base_checked ? t.baseChecked : t.baseNotChecked }}
              </span>
            </div>
          </header>

          <ul v-if="project.coverage.some((c) => c.reason)" class="arch-coverage">
            <li v-for="cov in project.coverage.filter((c) => c.reason)" :key="cov.check">
              <span class="arch-code">{{ safeText(cov.check) }}</span>
              <span class="arch-muted">{{ cov.completeness }}</span>
              <ProseText :text="cov.reason ?? ''" />
            </li>
          </ul>

          <div v-if="project.findings.length" class="arch-findings">
            <article
              v-for="(item, idx) in project.findings"
              :key="`${item.check}:${item.key}:${idx}`"
              class="arch-finding"
            >
              <div class="arch-meta">
                <StatusBadge :value="item.change ?? 'UNKNOWN'" />
                <span class="arch-code">{{ safeText(item.check) }}</span>
                <CodePlace v-if="item.code_ref" :code="item.code_ref" :links="links" />
              </div>
              <p class="arch-message"><ProseText :text="item.message" /></p>
              <pre v-if="item.picture.length" class="arch-picture">{{
                safeText(item.picture.join('\n'))
              }}</pre>
            </article>
          </div>

          <div v-if="project.fixed?.length" class="arch-fixed">
            <p class="arch-label">{{ t.fixedInHead }}</p>
            <ul>
              <li v-for="fixed in project.fixed" :key="`${fixed.check}:${fixed.key}`">
                <span class="arch-code">{{ safeText(fixed.check) }}</span>:
                <ProseText :text="fixed.message" />
              </li>
            </ul>
          </div>

          <ul v-if="project.limitations?.length" class="arch-limitations">
            <li v-for="lim in project.limitations" :key="lim">
              <span class="arch-label">{{ t.limitation }}</span>
              <ProseText :text="lim" />
            </li>
          </ul>
        </article>
      </div>

      <div v-else class="arch-standalone">
        <article v-for="f in standalonePictures" :key="f.id" class="arch-finding">
          <div class="arch-meta">
            <span v-if="f.rule_id" class="arch-code">{{ safeText(f.rule_id) }}</span>
            <a :href="`#finding-${f.id}`" class="arch-link">
              <ProseText :text="f.title" />
            </a>
          </div>
          <pre class="arch-picture">{{ safeText(f.picture ?? '') }}</pre>
        </article>
      </div>
    </div>
  </section>
</template>

<style scoped>
.arch-section {
  border-block-start: 1px solid var(--border);
  padding-block-start: 1rem;
}

.arch-body {
  margin-block-start: 1.5rem;
}

.arch-project + .arch-project {
  margin-block-start: 2.5rem;
  padding-block-start: 2rem;
  border-block-start: 1px solid var(--border);
}

.arch-project-head {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 0.5rem 1rem;
}

.arch-project-title {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.5rem;
  font: 500 clamp(1.35rem, 2.4vw, 1.75rem) / 1.2 var(--report-display);
  letter-spacing: -0.01em;
}

.arch-language {
  text-transform: capitalize;
}

.arch-project-path,
.arch-code {
  font-family: var(--font-mono);
  font-size: 0.8rem;
  overflow-wrap: anywhere;
}

.arch-project-path {
  color: var(--muted-foreground);
  letter-spacing: 0;
}

.arch-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.5rem;
  font-size: 0.8rem;
}

.arch-muted {
  color: var(--muted-foreground);
}

.arch-coverage {
  margin-block-start: 0.75rem;
  padding-block-start: 0.75rem;
  border-block-start: 1px solid var(--border);
  font-size: 0.85rem;
}

.arch-coverage li {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.5rem;
  padding-block: 0.35rem;
  color: var(--muted-foreground);
}

.arch-coverage .arch-code {
  color: var(--foreground);
}

.arch-findings {
  margin-block-start: 1rem;
  border-block-start: 1px solid var(--border);
}

.arch-finding {
  padding-block: 1rem;
  border-block-end: 1px solid var(--border);
}

.arch-finding:last-child {
  border-block-end: 0;
}

.arch-message {
  margin-block-start: 0.4rem;
  font-size: 0.95rem;
  line-height: 1.55;
}

.arch-link {
  font-weight: 500;
  text-decoration: underline;
  text-decoration-color: var(--border);
  text-underline-offset: 0.2em;
}

.arch-picture {
  margin-block-start: 0.75rem;
  padding: 0.75rem;
  overflow-x: auto;
  border: 1px solid var(--border);
  background: var(--muted);
  font: 0.75rem/1.55 var(--font-mono);
  white-space: pre;
}

.arch-fixed,
.arch-limitations {
  margin-block-start: 0.9rem;
  font-size: 0.85rem;
  color: var(--muted-foreground);
}

.arch-fixed li,
.arch-limitations li {
  padding-block: 0.2rem;
}

.arch-label {
  font-weight: 600;
  color: var(--foreground);
}

@media print {
  .arch-project,
  .arch-finding,
  .arch-picture {
    break-inside: avoid;
  }
}
</style>
