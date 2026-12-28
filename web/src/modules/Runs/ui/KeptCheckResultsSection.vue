<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { StatusBadge } from '@/modules/Ui'

import type { Lang } from '../i18n'
import { hex } from '../report'
import ProseText from './ProseText.vue'

const props = defineProps<{
  results: Schemas['KeptCheckReplayResult'][]
  language?: Lang
}>()

const ru = computed(() => props.language === 'ru')

function replayReason(status: Schemas['KeptCheckReplayStatus']): string | null {
  return 'reason' in status ? status.reason : null
}
</script>

<template>
  <div v-if="results.length" class="overflow-x-auto rounded-lg border bg-card">
    <table class="w-full text-left text-sm">
      <thead class="border-b text-xs text-muted-foreground">
        <tr>
          <th class="px-3 py-2 font-medium">{{ ru ? 'Статус' : 'Status' }}</th>
          <th class="px-3 py-2 font-medium">{{ ru ? 'Сценарий' : 'Scenario' }}</th>
          <th class="px-3 py-2 font-medium">{{ ru ? 'Источник' : 'Source' }}</th>
          <th class="px-3 py-2 font-medium">{{ ru ? 'Детали' : 'Details' }}</th>
        </tr>
      </thead>
      <tbody class="divide-y">
        <tr v-for="item in results" :key="item.check_id">
          <td class="px-3 py-2 align-top">
            <div class="flex flex-wrap gap-1.5">
              <StatusBadge :value="item.status.status" />
              <StatusBadge v-if="replayReason(item.status)" :value="replayReason(item.status)" />
            </div>
          </td>
          <td class="max-w-xs px-3 py-2 align-top">
            <p class="font-medium"><ProseText :text="item.title" /></p>
            <p class="font-mono text-xs text-muted-foreground">{{ item.check_id.slice(0, 8) }}</p>
          </td>
          <td class="px-3 py-2 align-top font-mono text-xs text-muted-foreground">
            <template v-if="item.source_change_number"
              >PR #{{ item.source_change_number }} ·
            </template>
            {{ hex(item.source_head_oid).slice(0, 7) }}
          </td>
          <td class="max-w-md px-3 py-2 align-top text-xs text-muted-foreground">
            <ProseText :text="item.detail" />
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
