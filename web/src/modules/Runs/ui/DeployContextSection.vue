<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { StatusBadge } from '@/modules/Ui'

import type { Lang } from '../i18n'
import { hex, safeText, type AnyCodeLinks } from '../report'
import CodePlace from './CodePlace.vue'
import ProseText from './ProseText.vue'

const props = defineProps<{
  context: Schemas['DeployContextFacts']
  links?: AnyCodeLinks
  language?: Lang
}>()

const l = computed(() =>
  props.language === 'ru'
    ? {
        revisions: 'Ревизии',
        services: 'Затронутые сервисы',
        manifests: 'маниф.',
        permissions: 'прав',
        observability: 'наблюд.',
        missing: 'Отсутствующий контекст',
        alerts: 'Алерты и метрики',
        updated: 'обновлён',
        unchanged: 'не обновлён',
        analyzers: 'Анализаторы инфраструктуры',
        imported: 'Импортированные CI-артефакты',
        unmapped: 'Несопоставленные пакеты',
        limitations: 'Ограничения',
      }
    : {
        revisions: 'Revisions',
        services: 'Mapped services',
        manifests: 'manifests',
        permissions: 'permissions',
        observability: 'observability',
        missing: 'Missing context',
        alerts: 'Alert & metric contracts',
        updated: 'updated',
        unchanged: 'unchanged',
        analyzers: 'Infrastructure analyzers',
        imported: 'Imported CI artifacts',
        unmapped: 'Unmapped packages',
        limitations: 'Limitations',
      },
)
</script>

<template>
  <div class="space-y-4 text-sm">
    <p class="font-mono text-xs text-muted-foreground">
      {{ l.revisions }}: HEAD {{ hex(context.head_oid).slice(0, 12) }} · BASE
      {{ hex(context.diff_base_oid).slice(0, 12) }} · TARGET
      {{ hex(context.target_tip_oid).slice(0, 12) }}
    </p>

    <div v-if="context.services?.length" class="space-y-2">
      <h4 class="text-xs font-medium text-muted-foreground uppercase">{{ l.services }}</h4>
      <ul class="divide-y rounded-md border bg-card">
        <li v-for="svc in context.services" :key="svc.name" class="space-y-1 p-3 text-xs">
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-mono font-medium text-foreground">{{ safeText(svc.name) }}</span>
            <span class="text-muted-foreground">({{ safeText(svc.mapping_source) }})</span>
            <span class="ml-auto text-muted-foreground tabular-nums">
              {{ svc.manifests?.length ?? 0 }} {{ l.manifests }} ·
              {{ svc.permissions?.length ?? 0 }} {{ l.permissions }} ·
              {{ svc.observability?.length ?? 0 }} {{ l.observability }}
            </span>
          </div>
          <p v-if="svc.matched_changed_paths?.length" class="font-mono text-muted-foreground">
            {{ svc.matched_changed_paths.map(safeText).join(', ') }}
          </p>
          <ul v-if="svc.missing_context?.length" class="space-y-0.5 text-muted-foreground">
            <li v-for="m in svc.missing_context" :key="m">
              {{ l.missing }}: <ProseText :text="m" />
            </li>
          </ul>
        </li>
      </ul>
    </div>

    <div v-if="context.alert_references?.length" class="space-y-2">
      <h4 class="text-xs font-medium text-muted-foreground uppercase">{{ l.alerts }}</h4>
      <ul class="space-y-1.5 text-xs">
        <li
          v-for="(a, idx) in context.alert_references"
          :key="`${a.path}-${a.metric_name}-${idx}`"
          class="flex flex-wrap items-center gap-2"
        >
          <StatusBadge :value="a.updated_in_change ? 'COMPLETED' : 'UNKNOWN'" />
          <span>{{ a.updated_in_change ? l.updated : l.unchanged }}</span>
          <span class="font-mono">{{ safeText(a.metric_name) }}</span>
          <span v-if="a.renamed_to" class="font-mono text-muted-foreground">
            → {{ safeText(a.renamed_to) }}
          </span>
          <span v-if="a.alert_name" class="text-muted-foreground">
            ({{ safeText(a.format) }}: {{ safeText(a.alert_name) }})
          </span>
          <CodePlace :code="a.code_ref" :links="links" />
        </li>
      </ul>
    </div>

    <div v-if="context.analyzers?.length" class="space-y-1.5 text-xs">
      <h4 class="font-medium text-muted-foreground uppercase">{{ l.analyzers }}</h4>
      <ul class="space-y-1">
        <li
          v-for="az in context.analyzers"
          :key="az.tool"
          class="flex flex-wrap items-center gap-2"
        >
          <span class="font-mono font-medium">{{ safeText(az.tool) }}</span>
          <StatusBadge :value="az.status" />
          <span class="text-muted-foreground tabular-nums">
            {{ az.files?.length ?? 0 }} files · {{ az.validated_resources }} resources ·
            {{ az.diagnostics_count }} diagnostics
          </span>
        </li>
      </ul>
    </div>

    <p v-if="context.imported_infra?.length" class="text-xs text-muted-foreground">
      <span class="font-medium text-foreground">{{ l.imported }}:</span>
      {{ context.imported_infra.map(safeText).join('; ') }}
    </p>

    <p v-if="context.unmapped_packages?.length" class="text-xs text-muted-foreground">
      <span class="font-medium text-foreground">{{ l.unmapped }}:</span>
      {{ context.unmapped_packages.map(safeText).join(', ') }}
    </p>

    <ul v-if="context.limitations?.length" class="space-y-0.5 text-xs text-muted-foreground">
      <li v-for="lim in context.limitations" :key="lim">
        <span class="font-medium text-foreground">{{ l.limitations }}:</span>
        {{ ' ' }}<ProseText :text="lim" />
      </li>
    </ul>
  </div>
</template>
