<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { ProseText, safeText, type Lang } from '@/modules/Runs'

const props = defineProps<{
  project: Schemas['ProjectReviewMeta']
  findings: Schemas['ReportFinding'][]
  lang: Lang
}>()

const ru = computed(() => props.lang === 'ru')

const findingTitles = computed(() => {
  const map = new Map<string, string>()
  for (const f of props.findings) {
    map.set(f.id, f.title)
  }
  return map
})

function labelFor(id: string): string {
  return findingTitles.value.get(id) ?? id
}
</script>

<template>
  <section data-section="project-review" class="space-y-4">
    <div v-if="project.synthesis" data-section="synthesis" class="report-priorities space-y-3">
      <p class="report-kicker">
        {{
          ru
            ? 'Совет · рекомендательный синтез (не меняет вердикт и покрытие)'
            : 'Advice · advisory synthesis (does not change verdict or coverage)'
        }}
      </p>
      <p v-if="project.synthesis.summary" class="text-sm">
        <ProseText :text="project.synthesis.summary" />
      </p>
      <ol v-if="project.synthesis.themes.length" class="priority-list">
        <li v-for="theme in project.synthesis.themes" :key="`${theme.priority}:${theme.title}`">
          <span class="priority-number">{{ String(theme.priority).padStart(2, '0') }}</span>
          <div class="min-w-0 space-y-1">
            <p class="font-medium"><ProseText :text="theme.title" /></p>
            <p class="text-sm text-muted-foreground">
              <ProseText :text="theme.recommendation" />
            </p>
            <div class="flex flex-wrap gap-2 text-xs">
              <a
                v-for="fid in theme.finding_ids"
                :key="fid"
                :href="`#finding-${fid}`"
                class="font-mono underline"
              >
                <ProseText :text="labelFor(fid)" />
              </a>
            </div>
          </div>
          <span class="font-mono text-xs text-muted-foreground">
            {{ theme.finding_ids.length }}
          </span>
        </li>
      </ol>
    </div>

    <details
      v-if="project.selected?.length || project.carried_forward?.length"
      data-section="selection"
      class="rounded-lg border bg-card p-4 text-sm"
    >
      <summary class="cursor-pointer font-medium">
        {{
          ru
            ? `Выбранные файлы (${project.selected?.length ?? 0}, окно ${project.window_days} дн.${
                project.carried_forward?.length
                  ? `, перенесено ${project.carried_forward.length}`
                  : ''
              })`
            : `Selected files (${project.selected?.length ?? 0}, ${project.window_days}d window${
                project.carried_forward?.length
                  ? `, ${project.carried_forward.length} carried forward`
                  : ''
              })`
        }}
      </summary>
      <p v-if="project.continued_from" class="mt-2 font-mono text-xs text-muted-foreground">
        {{ ru ? 'Продолжение прогона:' : 'Continued from:' }}
        {{ safeText(project.continued_from) }}
      </p>
      <ul v-if="project.selected?.length" class="mt-3 space-y-1">
        <li
          v-for="item in project.selected"
          :key="item.path"
          class="flex flex-wrap items-baseline gap-2"
        >
          <span class="font-mono text-xs text-muted-foreground">#{{ item.rank }}</span>
          <span class="font-mono text-xs break-all">{{ safeText(item.path) }}</span>
          <span class="text-xs text-muted-foreground">— <ProseText :text="item.reason" /></span>
        </li>
      </ul>
    </details>
  </section>
</template>
