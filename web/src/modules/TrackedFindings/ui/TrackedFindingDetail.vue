<script setup lang="ts">
import { formatAge, formatTime } from '@/common/utilities/formatTime'
import type { Schemas } from '@/modules/Api'
import { StatusBadge, statusLabel } from '@/modules/Ui'

defineProps<{ detail: Schemas['TrackedFindingDetail'] }>()
</script>

<template>
  <div class="space-y-6">
    <div class="flex flex-wrap items-center gap-2">
      <StatusBadge :value="detail.summary.severity" />
      <StatusBadge :value="detail.summary.state" />
      <StatusBadge :value="detail.summary.last_check_outcome" />
      <span class="font-mono text-xs text-muted-foreground">
        {{ detail.summary.repository.full_name }}@{{ detail.summary.target_branch }}
      </span>
      <span v-if="detail.summary.rule_id" class="font-mono text-xs">
        {{ detail.summary.rule_id
        }}<template
          v-if="detail.summary.rule_version !== null && detail.summary.rule_version !== undefined"
        >
          v{{ detail.summary.rule_version }}</template
        >
      </span>
      <span class="text-xs text-muted-foreground">
        Age: {{ formatAge(detail.summary.age_seconds) }}
      </span>
    </div>

    <dl class="grid gap-3 rounded-md border p-4 text-sm sm:grid-cols-2">
      <div>
        <dt class="text-xs text-muted-foreground">Location</dt>
        <dd class="font-mono text-xs">
          {{ detail.summary.path ?? '—'
          }}<template v-if="detail.summary.path && detail.summary.start_line"
            >:{{ detail.summary.start_line
            }}<template v-if="detail.summary.end_line">–{{ detail.summary.end_line }}</template>
          </template>
        </dd>
      </div>
      <div>
        <dt class="text-xs text-muted-foreground">Original pull request</dt>
        <dd class="space-x-2">
          <RouterLink :to="`/changes/${detail.summary.first_change_id}`" class="underline">
            #{{ detail.summary.first_change_number ?? detail.summary.first_change_id }}
          </RouterLink>
          <RouterLink
            :to="`/runs/${detail.summary.first_run_id}`"
            class="text-xs text-muted-foreground underline"
          >
            run
          </RouterLink>
          <RouterLink
            v-if="detail.summary.first_finding_row_id"
            :to="`/findings/${detail.summary.first_finding_row_id}`"
            class="text-xs text-muted-foreground underline"
          >
            PR finding
          </RouterLink>
        </dd>
      </div>
      <div>
        <dt class="text-xs text-muted-foreground">Last check</dt>
        <dd>
          {{ formatTime(detail.summary.last_checked_at) }}
          <span v-if="detail.summary.last_check_reason" class="text-muted-foreground">
            — {{ detail.summary.last_check_reason }}
          </span>
        </dd>
      </div>
      <div v-if="detail.summary.proposed_fix_change_id">
        <dt class="text-xs text-muted-foreground">Proposed fix (open PR)</dt>
        <dd>
          <RouterLink :to="`/changes/${detail.summary.proposed_fix_change_id}`" class="underline">
            PR #{{
              detail.summary.proposed_fix_change_number ?? detail.summary.proposed_fix_change_id
            }}
          </RouterLink>
          <span v-if="detail.summary.proposed_fix_basis" class="text-xs text-muted-foreground">
            — {{ detail.summary.proposed_fix_basis }}
          </span>
        </dd>
      </div>
      <div v-if="detail.summary.resolved_at">
        <dt class="text-xs text-muted-foreground">
          {{ detail.summary.state === 'OBSOLETE' ? 'Marked obsolete by' : 'Resolved by' }}
        </dt>
        <dd class="space-x-2">
          <RouterLink
            v-if="detail.summary.resolved_change_id"
            :to="`/changes/${detail.summary.resolved_change_id}`"
            class="underline"
          >
            PR #{{ detail.summary.resolved_change_number ?? detail.summary.resolved_change_id }}
          </RouterLink>
          <RouterLink
            v-else-if="detail.summary.resolved_run_id"
            :to="`/runs/${detail.summary.resolved_run_id}`"
            class="underline"
          >
            Project review
          </RouterLink>
          <span class="text-xs text-muted-foreground">
            ({{ formatTime(detail.summary.resolved_at) }})
          </span>
          <div v-if="detail.summary.resolved_basis" class="text-xs text-muted-foreground">
            {{ detail.summary.resolved_basis }}
          </div>
        </dd>
      </div>
      <div v-if="detail.summary.accepted_at">
        <dt class="text-xs text-muted-foreground">Risk accepted</dt>
        <dd>
          {{ detail.summary.accepted_reason }}
          <span class="text-xs text-muted-foreground">
            — {{ detail.summary.accepted_by }}, {{ formatTime(detail.summary.accepted_at) }}
          </span>
        </dd>
      </div>
    </dl>

    <section v-if="detail.original_finding" class="space-y-2 text-sm">
      <h3 class="font-medium">Original finding</h3>
      <p>{{ detail.original_finding.explanation }}</p>
      <p><span class="font-medium">Consequence.</span> {{ detail.original_finding.consequence }}</p>
      <p v-if="detail.original_finding.suggested_action">
        <span class="font-medium">Suggested.</span> {{ detail.original_finding.suggested_action }}
      </p>
    </section>

    <section>
      <h3 class="mb-2 font-medium">Observation history ({{ detail.observations.length }})</h3>
      <ol class="space-y-2 text-sm">
        <li
          v-for="obs in detail.observations"
          :key="obs.id"
          class="flex flex-wrap items-center gap-2 rounded-md border px-3 py-2"
        >
          <span class="text-xs text-muted-foreground">{{ formatTime(obs.at) }}</span>
          <StatusBadge :value="obs.kind" />
          <StatusBadge :value="obs.outcome" />
          <span class="text-xs text-muted-foreground">{{ statusLabel(obs.source_kind) }}</span>
          <RouterLink
            v-if="obs.change_id"
            :to="`/changes/${obs.change_id}`"
            class="text-xs underline"
          >
            PR #{{ obs.change_number ?? obs.change_id }}
          </RouterLink>
          <RouterLink v-else-if="obs.run_id" :to="`/runs/${obs.run_id}`" class="text-xs underline">
            run
          </RouterLink>
          <span>{{ obs.reason }}</span>
          <span v-if="obs.actor" class="text-xs text-muted-foreground">by {{ obs.actor }}</span>
        </li>
      </ol>
    </section>
  </div>
</template>
