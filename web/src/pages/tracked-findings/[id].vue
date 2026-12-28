<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'

import { can, useMe } from '@/modules/Session'
import { AcceptRiskForm, TrackedFindingDetail, useTrackedFinding } from '@/modules/TrackedFindings'
import { Card, CardContent, CardHeader, CardTitle, ErrorNotice, Skeleton } from '@/modules/Ui'

const route = useRoute()
const id = computed(() => Number(route.params.id))
const tracked = useTrackedFinding(id)
const { data: me } = useMe()
const canAcceptRisk = computed(() => {
  const summary = tracked.data.value?.summary
  return summary?.state === 'OPEN' && can(me.value, 'triage', summary.repository.id)
})
</script>

<template>
  <ErrorNotice v-if="tracked.error.value" :error="tracked.error.value" />
  <Skeleton v-else-if="!tracked.data.value" class="h-40 w-full" />
  <div v-else class="grid gap-8 lg:grid-cols-[1fr_20rem]">
    <div class="space-y-2">
      <h1 class="text-xl font-semibold">{{ tracked.data.value.summary.title }}</h1>
      <RouterLink to="/tracked-findings" class="text-sm text-muted-foreground hover:underline">
        All tracked findings
      </RouterLink>
      <TrackedFindingDetail :detail="tracked.data.value" class="pt-4" />
    </div>
    <div v-if="canAcceptRisk" :key="id" class="space-y-6">
      <Card>
        <CardHeader><CardTitle>Accept risk</CardTitle></CardHeader>
        <CardContent><AcceptRiskForm :tracked-finding-id="id" /></CardContent>
      </Card>
    </div>
  </div>
</template>
