<script setup lang="ts">
import { formatAge, formatTime } from '@/common/utilities/formatTime'
import type { Schemas } from '@/modules/Api'
import {
  StatusBadge,
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableHead,
  TableHeader,
  TableRow,
} from '@/modules/Ui'

defineProps<{
  items: Schemas['TrackedFindingSummary'][]
  counts?: Schemas['TrackedFindingCounts']
}>()
</script>

<template>
  <div class="space-y-4">
    <div v-if="counts" class="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-6">
      <div class="rounded-md border p-3">
        <div class="text-xs text-muted-foreground">Total</div>
        <div class="text-lg font-semibold tabular-nums">{{ counts.total }}</div>
      </div>
      <div class="rounded-md border p-3">
        <div class="text-xs text-muted-foreground">Open</div>
        <div class="text-lg font-semibold tabular-nums">{{ counts.open }}</div>
      </div>
      <div class="rounded-md border p-3">
        <div class="text-xs text-muted-foreground">Proposed fix</div>
        <div class="text-lg font-semibold tabular-nums">{{ counts.with_proposed_fix }}</div>
      </div>
      <div class="rounded-md border p-3">
        <div class="text-xs text-muted-foreground">Resolved</div>
        <div class="text-lg font-semibold tabular-nums">{{ counts.resolved }}</div>
      </div>
      <div class="rounded-md border p-3">
        <div class="text-xs text-muted-foreground">Obsolete</div>
        <div class="text-lg font-semibold tabular-nums">{{ counts.obsolete }}</div>
      </div>
      <div class="rounded-md border p-3">
        <div class="text-xs text-muted-foreground">Accepted risk</div>
        <div class="text-lg font-semibold tabular-nums">{{ counts.accepted_risk }}</div>
      </div>
    </div>

    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>Severity</TableHead>
          <TableHead>Tracked finding</TableHead>
          <TableHead>Path</TableHead>
          <TableHead>Age</TableHead>
          <TableHead>Original PR</TableHead>
          <TableHead>Last check</TableHead>
          <TableHead>Resolution</TableHead>
          <TableHead>State</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        <TableEmpty v-if="!items.length" :colspan="8">No tracked findings.</TableEmpty>
        <TableRow v-for="item in items" :key="item.id">
          <TableCell><StatusBadge :value="item.severity" /></TableCell>
          <TableCell class="max-w-sm whitespace-normal">
            <RouterLink :to="`/tracked-findings/${item.id}`" class="font-medium hover:underline">
              {{ item.title }}
            </RouterLink>
            <div class="mt-0.5 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
              <span class="font-mono"
                >{{ item.repository.full_name }}@{{ item.target_branch }}</span
              >
              <span v-if="item.rule_id" class="font-mono">
                {{ item.rule_id
                }}<template v-if="item.rule_version !== null && item.rule_version !== undefined">
                  v{{ item.rule_version }}</template
                >
              </span>
            </div>
          </TableCell>
          <TableCell class="font-mono text-xs">
            {{ item.path ?? '—'
            }}<template v-if="item.path && item.start_line">:{{ item.start_line }}</template>
          </TableCell>
          <TableCell class="text-muted-foreground tabular-nums">
            {{ formatAge(item.age_seconds) }}
          </TableCell>
          <TableCell>
            <RouterLink :to="`/changes/${item.first_change_id}`" class="hover:underline">
              #{{ item.first_change_number ?? item.first_change_id }}
            </RouterLink>
          </TableCell>
          <TableCell class="max-w-xs whitespace-normal">
            <div class="flex flex-wrap items-center gap-1.5">
              <StatusBadge :value="item.last_check_outcome" />
              <span class="text-xs text-muted-foreground">{{
                formatTime(item.last_checked_at)
              }}</span>
            </div>
            <div v-if="item.last_check_reason" class="mt-0.5 text-xs text-muted-foreground">
              {{ item.last_check_reason }}
            </div>
          </TableCell>
          <TableCell class="text-sm">
            <template v-if="item.state === 'RESOLVED' || item.state === 'OBSOLETE'">
              <RouterLink
                v-if="item.resolved_change_id"
                :to="`/changes/${item.resolved_change_id}`"
                class="hover:underline"
              >
                PR #{{ item.resolved_change_number ?? item.resolved_change_id }}
              </RouterLink>
              <RouterLink
                v-else-if="item.resolved_run_id"
                :to="`/runs/${item.resolved_run_id}`"
                class="hover:underline"
              >
                Project review
              </RouterLink>
              <span v-else class="text-muted-foreground">—</span>
            </template>
            <template v-else-if="item.state === 'ACCEPTED_RISK'">
              <span class="text-xs text-muted-foreground">
                by {{ item.accepted_by ?? 'triage' }}
              </span>
            </template>
            <template v-else-if="item.proposed_fix_change_id">
              <RouterLink :to="`/changes/${item.proposed_fix_change_id}`" class="text-xs underline">
                Proposed PR #{{ item.proposed_fix_change_number ?? item.proposed_fix_change_id }}
              </RouterLink>
            </template>
            <span v-else class="text-muted-foreground">—</span>
          </TableCell>
          <TableCell><StatusBadge :value="item.state" /></TableCell>
        </TableRow>
      </TableBody>
    </Table>
  </div>
</template>
