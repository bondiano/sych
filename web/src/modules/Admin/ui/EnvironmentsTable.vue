<script setup lang="ts">
import { counted } from '@/common/utilities/counted'
import { formatAge, formatTime } from '@/common/utilities/formatTime'
import type { Schemas } from '@/modules/Api'
import {
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableHead,
  TableHeader,
  TableRow,
} from '@/modules/Ui'

import RuntimeStatusBadge from './RuntimeStatusBadge.vue'

defineProps<{ environments: Schemas['EnvironmentTemplateRecord'][] }>()

function shortDigest(digest: string): string {
  const prefix = digest.startsWith('sha256:') ? 7 : 0
  return digest.length > prefix + 12 ? digest.slice(0, prefix + 12) : digest
}

function formatDurationMs(ms: number): string {
  if (ms < 1000) return `${ms} ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`
  return formatAge(ms / 1000)
}
</script>

<template>
  <Table>
    <TableHeader>
      <TableRow>
        <TableHead>Scope &amp; recipe</TableHead>
        <TableHead>Status</TableHead>
        <TableHead>Digest</TableHead>
        <TableHead>Usage</TableHead>
        <TableHead>Last used</TableHead>
      </TableRow>
    </TableHeader>
    <TableBody>
      <TableEmpty v-if="!environments.length" :colspan="5">
        No prepared runtime environments.
      </TableEmpty>
      <TableRow v-for="env in environments" :key="env.environment_id">
        <TableCell class="whitespace-normal">
          <div class="font-mono text-xs">{{ env.access_scope }}</div>
          <div class="text-xs text-muted-foreground">
            {{ env.recipe_name }} · {{ env.profile_name }} · {{ env.image }} ({{ env.platform }})
            <template v-if="env.seed"> · seed {{ env.seed }}</template>
          </div>
        </TableCell>
        <TableCell>
          <RuntimeStatusBadge :value="env.state" />
        </TableCell>
        <TableCell class="font-mono text-xs" :title="env.environment_id">
          {{ shortDigest(env.environment_id) }}
        </TableCell>
        <TableCell class="text-xs text-muted-foreground tabular-nums">
          <div>{{ counted(env.reuse_count, 'reuse') }}</div>
          <div>prep {{ formatDurationMs(env.prep_duration_ms) }}</div>
        </TableCell>
        <TableCell class="text-muted-foreground">
          <div>{{ formatTime(env.last_used_at) }}</div>
          <div class="text-xs">expires {{ formatTime(env.expires_at) }}</div>
        </TableCell>
      </TableRow>
    </TableBody>
  </Table>
</template>
