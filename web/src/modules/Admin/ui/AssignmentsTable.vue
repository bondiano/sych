<script setup lang="ts">
import { formatTime } from '@/common/utilities/formatTime'
import type { Schemas } from '@/modules/Api'
import {
  statusLabel,
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableHead,
  TableHeader,
  TableRow,
} from '@/modules/Ui'

import RuntimeStatusBadge from './RuntimeStatusBadge.vue'

const props = defineProps<{
  assignments: Schemas['CheckAssignment'][]
  workerNames?: ReadonlyMap<string, string>
}>()

function workerLabel(workerId: string | null | undefined): string {
  if (!workerId) return 'unassigned'
  return props.workerNames?.get(workerId) ?? workerId.slice(0, 8)
}
</script>

<template>
  <Table>
    <TableHeader>
      <TableRow>
        <TableHead>Assignment</TableHead>
        <TableHead>Run &amp; worker</TableHead>
        <TableHead>Profile &amp; check</TableHead>
        <TableHead>Status</TableHead>
        <TableHead>Timing</TableHead>
        <TableHead>Error</TableHead>
      </TableRow>
    </TableHeader>
    <TableBody>
      <TableEmpty v-if="!assignments.length" :colspan="6">No check assignments.</TableEmpty>
      <TableRow v-for="a in assignments" :key="a.assignment_id">
        <TableCell>
          <div class="font-mono text-xs" :title="a.assignment_id">
            {{ a.assignment_id.slice(0, 8) }}
          </div>
          <div class="font-mono text-xs text-muted-foreground">{{ a.access_scope }}</div>
        </TableCell>
        <TableCell>
          <div>
            <RouterLink :to="`/runs/${a.run_id}`" class="font-mono text-xs hover:underline">
              {{ a.run_id.slice(0, 8) }}
            </RouterLink>
          </div>
          <div class="text-xs text-muted-foreground" :title="a.worker_id ?? ''">
            {{ workerLabel(a.worker_id) }}
          </div>
        </TableCell>
        <TableCell class="whitespace-normal">
          <div class="font-mono text-xs">{{ a.profile_name }}</div>
          <div class="text-xs text-muted-foreground">
            {{ a.scenario_id }} · {{ statusLabel(a.side) }} · {{ a.platform }}
          </div>
        </TableCell>
        <TableCell>
          <RuntimeStatusBadge :value="a.state" />
          <div class="text-xs text-muted-foreground tabular-nums">
            {{ a.attempts }} / {{ a.max_attempts }}
          </div>
        </TableCell>
        <TableCell class="text-muted-foreground">
          <div>{{ formatTime(a.created_at) }}</div>
          <div v-if="a.finished_at != null" class="text-xs">
            finished {{ formatTime(a.finished_at) }}
          </div>
          <div v-else-if="a.lease_until != null" class="text-xs">
            leased to {{ formatTime(a.lease_until) }}
          </div>
          <div v-else class="text-xs">deadline {{ formatTime(a.deadline) }}</div>
        </TableCell>
        <TableCell class="max-w-xs truncate text-muted-foreground" :title="a.error ?? ''">
          {{ a.error ?? '' }}
        </TableCell>
      </TableRow>
    </TableBody>
  </Table>
</template>
