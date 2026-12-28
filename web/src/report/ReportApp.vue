<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'

import type { Schemas } from '@/modules/Api'
import {
  agentPrompt,
  CopyPrompt,
  DeployContextSection,
  KeptCheckResultsSection,
  place,
  ProseText,
  RequirementsSection,
  RevisionContinuityBanner,
  RuntimeObservationsView,
  safeText,
  strings,
} from '@/modules/Runs'
import { StatusBadge } from '@/modules/Ui'

import ReportArchitecture from './ReportArchitecture.vue'
import ReportCollapsedDetails from './ReportCollapsedDetails.vue'
import ReportFilters from './ReportFilters.vue'
import ReportFindingCard from './ReportFindingCard.vue'
import ReportGapsSection from './ReportGapsSection.vue'
import ReportHistory from './ReportHistory.vue'
import ReportLead from './ReportLead.vue'
import ReportProjectReview from './ReportProjectReview.vue'

const props = defineProps<{
  view: Schemas['ReportView'] | null
}>()

const severityFilter = ref<Schemas['Severity'] | ''>('')
const categoryFilter = ref<Schemas['FindingCategory'] | ''>('')
const fileQuery = ref('')

const lang = computed(() => props.view?.header.language ?? 'en')
const t = computed(() => strings(lang.value))
const links = computed(() => props.view?.header.code_links ?? undefined)

const openFindings = computed(() =>
  (props.view?.findings ?? []).filter((f) => f.lifecycle === 'OPEN'),
)

const filteredFindings = computed(() => {
  const q = fileQuery.value.trim().toLowerCase()
  return (props.view?.findings ?? []).filter((f) => {
    if (severityFilter.value && f.severity !== severityFilter.value) {
      return false
    }

    if (categoryFilter.value && f.category !== categoryFilter.value) {
      return false
    }

    if (q) {
      const matchesPath = f.anchors.some((a) => a.reference.path.toLowerCase().includes(q))
      if (!matchesPath) {
        return false
      }
    }

    return true
  })
})

interface FileGroup {
  key: string
  label: string
  findings: Schemas['ReportFinding'][]
}

const groupedByFile = computed<FileGroup[]>(() => {
  const map = new Map<string, Schemas['ReportFinding'][]>()
  for (const f of filteredFindings.value) {
    const file = f.anchors[0]?.reference.path ?? ''
    const list = map.get(file)
    if (list) {
      list.push(f)
    } else {
      map.set(file, [f])
    }
  }
  const groups: FileGroup[] = []
  for (const [key, findings] of map.entries()) {
    groups.push({
      key,
      label: key ? safeText(key) : t.value.noFileAnchor,
      findings,
    })
  }
  return groups
})

function resetFilters() {
  severityFilter.value = ''
  categoryFilter.value = ''
  fileQuery.value = ''
}

async function followFinding(event: MouseEvent, id: string) {
  if (filteredFindings.value.some((finding) => finding.id === id)) return
  event.preventDefault()
  resetFilters()
  await nextTick()
  location.hash = `finding-${id}`
  document.getElementById(`finding-${id}`)?.scrollIntoView()
}
</script>

<template>
  <main class="report-page">
    <p v-if="!view" class="rounded-lg border bg-card p-6 text-sm text-muted-foreground">
      Report payload is missing or invalid.
    </p>

    <template v-else>
      <ReportLead :view="view" />

      <ReportHistory v-if="view.project_history" :history="view.project_history" :lang="lang" />

      <ReportProjectReview
        v-if="view.project_review"
        :project="view.project_review"
        :findings="view.findings"
        :lang="lang"
      />

      <RevisionContinuityBanner
        v-if="view.revision_continuity"
        :continuity="view.revision_continuity"
        :language="lang"
      />

      <section v-if="view.requirements_check" data-section="requirements" class="space-y-3">
        <div class="report-section-top">
          <p class="report-kicker">
            {{ lang === 'ru' ? 'ТРЕБОВАНИЯ ЗАДАЧИ' : 'TASK REQUIREMENTS' }}
          </p>
          <h2 class="report-heading">
            {{ lang === 'ru' ? 'Проверка по требованиям' : 'Task requirements' }}
          </h2>
        </div>
        <RequirementsSection :report="view.requirements_check" :links="links" :language="lang" />
      </section>

      <section v-if="openFindings.length || view.fixes_patch" class="report-priorities">
        <h2 class="report-kicker">02 / {{ t.fixFirst }}</h2>
        <ol v-if="openFindings.length" class="priority-list">
          <li v-for="(f, idx) in openFindings" :key="f.id">
            <span class="priority-number">{{ String(idx + 1).padStart(2, '0') }}</span>
            <div class="min-w-0">
              <a
                :href="`#finding-${f.id}`"
                class="priority-link"
                @click="followFinding($event, f.id)"
              >
                <ProseText :text="f.suggested_action || f.title" />
              </a>
              <span
                v-if="f.anchors[0]"
                class="block font-mono text-xs break-all text-muted-foreground"
              >
                {{ place(f.anchors[0].reference) }}
              </span>
            </div>
            <StatusBadge :value="f.severity" />
          </li>
        </ol>
        <div class="flex flex-wrap items-start gap-2 print:hidden">
          <CopyPrompt
            v-if="openFindings.length"
            :text="agentPrompt(openFindings, lang)"
            :label="t.copyPromptAll"
            :language="lang"
          />
          <CopyPrompt
            v-if="view.fixes_patch"
            :text="view.fixes_patch"
            :label="t.copyPatchAll"
            :language="lang"
          />
        </div>
      </section>

      <!-- 3. Findings grouped by file, with filters -->
      <section data-section="findings" class="space-y-4">
        <div class="report-section-top">
          <p class="report-kicker">03 / {{ lang === 'ru' ? 'Код и diff' : 'Code and diff' }}</p>
          <h2 class="report-heading">{{ t.findingsByFile }}</h2>
        </div>
        <ReportFilters
          v-if="view.findings.length"
          v-model:severity="severityFilter"
          v-model:category="categoryFilter"
          v-model:file-query="fileQuery"
          :language="lang"
          @reset="resetFilters"
        />
        <div class="report-body" :class="{ 'with-files': groupedByFile.length }">
          <nav
            v-if="groupedByFile.length"
            class="file-index"
            :aria-label="lang === 'ru' ? 'Файлы' : 'Files'"
          >
            <p class="report-kicker">
              {{ lang === 'ru' ? 'Файлы' : 'Files' }} / {{ groupedByFile.length }}
            </p>
            <ul>
              <li v-for="group in groupedByFile" :key="group.key">
                <a :href="`#file-${group.findings[0]?.id}`">{{ group.label }}</a>
              </li>
            </ul>
          </nav>
          <p
            v-if="!view.findings.length"
            class="rounded-lg border bg-card p-4 text-sm text-muted-foreground"
          >
            {{ t.noFindings }}
          </p>
          <p
            v-else-if="!groupedByFile.length"
            class="rounded-lg border bg-card p-4 text-sm text-muted-foreground"
          >
            {{ t.noFilteredFindings }}
          </p>

          <div v-else class="space-y-6">
            <div v-for="group in groupedByFile" :key="group.key" class="min-w-0 space-y-2">
              <h3
                :id="`file-${group.findings[0]?.id}`"
                class="flex items-center gap-2 font-mono text-sm font-medium break-all"
              >
                <span>{{ group.label }}</span>
                <span class="font-sans text-xs font-normal text-muted-foreground tabular-nums">
                  ({{ group.findings.length }})
                </span>
              </h3>
              <div class="divide-y border-y bg-card">
                <ReportFindingCard
                  v-for="f in group.findings"
                  :key="f.id"
                  :finding="f"
                  :links="links"
                  :language="lang"
                />
              </div>
            </div>
          </div>
        </div>
      </section>

      <!-- 4. Gaps (as visible as findings) -->
      <ReportGapsSection :gaps="view.gaps" :links="links" :language="lang" />

      <section
        v-if="
          view.kept_check_results?.length ||
          view.runtime_decisions?.length ||
          view.runtime_comparisons?.length
        "
        data-section="runtime"
        class="space-y-4"
      >
        <div class="report-section-top">
          <p class="report-kicker">
            {{ lang === 'ru' ? 'RUNTIME И РЕГРЕССИИ' : 'RUNTIME & REGRESSIONS' }}
          </p>
          <h2 class="report-heading">
            {{
              lang === 'ru' ? 'Runtime-проверки и сохранённые сценарии' : 'Runtime & kept checks'
            }}
          </h2>
        </div>
        <KeptCheckResultsSection
          v-if="view.kept_check_results?.length"
          :results="view.kept_check_results"
          :language="lang"
        />
        <RuntimeObservationsView
          v-if="view.runtime_decisions?.length || view.runtime_comparisons?.length"
          :decisions="view.runtime_decisions ?? []"
          :comparisons="view.runtime_comparisons ?? []"
          :language="lang"
        />
      </section>

      <section v-if="view.deploy_context" data-section="deploy-context" class="space-y-3">
        <div class="report-section-top">
          <p class="report-kicker">
            {{ lang === 'ru' ? 'ВЫКЛАДКА И НАБЛЮДАЕМОСТЬ' : 'DEPLOYMENT & OBSERVABILITY' }}
          </p>
          <h2 class="report-heading">
            {{
              lang === 'ru'
                ? 'Контекст выкладки и наблюдаемости'
                : 'Deployment & observability context'
            }}
          </h2>
        </div>
        <DeployContextSection :context="view.deploy_context" :links="links" :language="lang" />
      </section>

      <!-- 5. Architecture pictures -->
      <ReportArchitecture
        :projects="view.architecture ?? []"
        :findings="view.findings"
        :links="links"
        :language="lang"
      />

      <!-- 6. Collapsed Policy, Obligations, Evidence and Scope -->
      <ReportCollapsedDetails :view="view" :links="links" :language="lang" />

      <footer class="report-footer">
        <strong>Sych</strong>
        <p>{{ t.advisoryNote }}</p>
      </footer>
    </template>
  </main>
</template>
