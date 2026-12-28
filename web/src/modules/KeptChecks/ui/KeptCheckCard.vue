<script setup lang="ts">
import { computed, ref } from 'vue'

import { counted } from '@/common/utilities/counted'
import { formatTime } from '@/common/utilities/formatTime'
import type { Schemas } from '@/modules/Api'
import {
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  statusLabel,
} from '@/modules/Ui'

import RetireKeptCheckForm from './RetireKeptCheckForm.vue'

const props = defineProps<{
  check: Schemas['KeptCheck']
  canRetire: boolean
}>()

const confirmingRetire = ref(false)
const testSpec = computed(() => props.check.scenario.focused_test)
const expectationCount = computed(() => props.check.scenario.expectations?.length ?? 0)
const shortHead = computed(() => props.check.source_head_oid.slice(0, 10))
</script>

<template>
  <Card>
    <CardHeader>
      <CardTitle class="flex flex-wrap items-center gap-2 text-base">
        <span>{{ check.title }}</span>
        <Badge
          variant="secondary"
          :class="
            check.state === 'RETIRED'
              ? 'bg-muted font-normal text-muted-foreground'
              : 'bg-emerald-100 font-normal text-emerald-900 dark:bg-emerald-950 dark:text-emerald-200'
          "
        >
          {{ statusLabel(check.state) }}
        </Badge>
        <Badge variant="outline" class="font-mono">{{ check.profile_name }}</Badge>
        <Badge variant="secondary">{{ statusLabel(testSpec.domain) }}</Badge>
      </CardTitle>
      <CardDescription class="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span> Saved by {{ check.created_by }} on {{ formatTime(check.created_at) }} </span>
        <template v-if="check.source_change_id != null">
          <span>·</span>
          <RouterLink :to="`/changes/${check.source_change_id}`" class="underline">
            PR #{{ check.source_change_number ?? check.source_change_id }}
          </RouterLink>
        </template>
        <template v-else-if="check.source_change_number != null">
          <span>·</span>
          <span>PR #{{ check.source_change_number }}</span>
        </template>
        <span>·</span>
        <span>
          Run
          <RouterLink :to="`/runs/${check.source_run_id}`" class="font-mono underline">
            {{ check.source_run_id.slice(0, 8) }}
          </RouterLink>
        </span>
        <span>·</span>
        <span class="font-mono text-xs">finding {{ check.source_finding_id }}</span>
      </CardDescription>
    </CardHeader>

    <CardContent class="space-y-3 text-sm">
      <div class="flex flex-wrap items-baseline gap-2">
        <span class="text-xs text-muted-foreground">Scope</span>
        <span
          v-for="path in check.scope_paths"
          :key="path"
          class="rounded border px-1.5 py-0.5 font-mono text-xs"
        >
          {{ path }}
        </span>
      </div>

      <p v-if="check.state === 'RETIRED'" class="text-xs text-muted-foreground">
        Retired
        <template v-if="check.retired_by">by {{ check.retired_by }}</template>
        <template v-if="check.retired_at"> on {{ formatTime(check.retired_at) }}</template>
        <template v-if="check.retired_reason"> — {{ check.retired_reason }}</template>
      </p>

      <details>
        <summary class="cursor-pointer text-xs text-muted-foreground">
          Scenario details ({{ testSpec.name }})
        </summary>
        <dl class="mt-2 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-xs">
          <dt class="text-muted-foreground">Invariant</dt>
          <dd>{{ testSpec.invariant_statement }}</dd>
          <dt class="text-muted-foreground">Setup</dt>
          <dd>{{ testSpec.setup }}</dd>
          <dt class="text-muted-foreground">Action</dt>
          <dd>{{ testSpec.action }}</dd>
          <template v-if="testSpec.target_tests.length">
            <dt class="text-muted-foreground">Target tests</dt>
            <dd class="font-mono">{{ testSpec.target_tests.join(', ') }}</dd>
          </template>
          <template v-if="testSpec.expected_events.length">
            <dt class="text-muted-foreground">Expected events</dt>
            <dd class="font-mono">{{ testSpec.expected_events.join(', ') }}</dd>
          </template>
          <template v-if="expectationCount > 0">
            <dt class="text-muted-foreground">Expectations</dt>
            <dd>{{ counted(expectationCount, 'expectation') }}</dd>
          </template>
          <template v-if="check.scenario.seed">
            <dt class="text-muted-foreground">Seed</dt>
            <dd class="font-mono">{{ check.scenario.seed }}</dd>
          </template>
          <dt class="text-muted-foreground">Source commit</dt>
          <dd class="font-mono">{{ shortHead }}</dd>
          <dt class="text-muted-foreground">Image digest</dt>
          <dd class="font-mono break-all">{{ check.profile_image_digest }}</dd>
        </dl>
      </details>

      <div v-if="canRetire && check.state === 'ACTIVE'" class="pt-1">
        <RetireKeptCheckForm
          v-if="confirmingRetire"
          :check-id="check.check_id"
          @cancel="confirmingRetire = false"
          @retired="confirmingRetire = false"
        />
        <Button v-else variant="outline" size="sm" @click="confirmingRetire = true">
          Retire
        </Button>
      </div>
    </CardContent>
  </Card>
</template>
