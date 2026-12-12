<script setup lang="ts">
import { computed } from 'vue'

import type { Schemas } from '@/modules/Api'
import { safeText, type Lang } from '@/modules/Runs'

import { leadCopy } from './leadCopy'

const props = defineProps<{
  routing: Schemas['ReviewRouting']
  lang: Lang
  variant: 'banner' | 'details'
}>()

const c = computed(() => leadCopy(props.lang))

const routingModeText = computed(() => {
  const r = props.routing
  const label = c.value.modeLabels[r.selected_mode] ?? safeText(r.selected_mode)
  if (r.requested_mode && r.requested_mode !== r.selected_mode) {
    return `${label} (${c.value.requestedMode}: ${safeText(r.requested_mode)})`
  }

  return label
})

const skippedChecksText = computed(() =>
  (props.routing.skipped_checks ?? [])
    .map((skip) => `${safeText(skip.check)} (${safeText(skip.reason)})`)
    .join('; '),
)
</script>

<template>
  <p v-if="variant === 'banner'" class="lead-note" data-label="routing">
    <strong>{{ routingModeText }}</strong> — {{ safeText(routing.reason) }}
    <template v-if="skippedChecksText"> · {{ c.skippedChecks }}: {{ skippedChecksText }} </template>
  </p>
  <template v-else>
    <div>
      <dt>{{ c.reviewMode }}</dt>
      <dd>{{ routingModeText }}</dd>
    </div>
    <div>
      <dt>{{ c.modeReason }}</dt>
      <dd>{{ safeText(routing.reason) }}</dd>
    </div>
    <div v-if="skippedChecksText">
      <dt>{{ c.skippedChecks }}</dt>
      <dd>{{ skippedChecksText }}</dd>
    </div>
  </template>
</template>
