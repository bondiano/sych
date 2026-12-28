<script setup lang="ts">
import { computed } from 'vue'

import { useQueryParam } from '@/common/composables/useQueryParam'
import { toId } from '@/common/utilities/toId'
import { RepositorySelect } from '@/modules/Session'
import {
  TrackedFindingFilters,
  TrackedFindingsTable,
  useTrackedFindings,
} from '@/modules/TrackedFindings'
import { ErrorNotice, LoadMore } from '@/modules/Ui'

const repository = useQueryParam('repository')
const targetBranch = useQueryParam('target_branch')
const state = useQueryParam('state')
const severity = useQueryParam('severity')
const path = useQueryParam('path')
const filter = computed(() => ({
  repository_id: toId(repository.value),
  target_branch: targetBranch.value,
  state: state.value,
  severity: severity.value,
  path: path.value,
}))
const tracked = useTrackedFindings(filter)
const rows = computed(() => tracked.data.value?.pages.flatMap((p) => p.items) ?? [])
const counts = computed(() => tracked.data.value?.pages[0]?.counts)
</script>

<template>
  <div class="space-y-4">
    <div class="flex flex-wrap items-center gap-3">
      <h1 class="mr-auto text-xl font-semibold">Tracked findings</h1>
      <RepositorySelect v-model="repository" />
      <TrackedFindingFilters
        v-model:state="state"
        v-model:severity="severity"
        v-model:target-branch="targetBranch"
        v-model:path="path"
      />
    </div>
    <ErrorNotice v-if="tracked.error.value" :error="tracked.error.value" />
    <TrackedFindingsTable :items="rows" :counts="counts" />
    <LoadMore
      :more="tracked.hasNextPage.value"
      :loading="tracked.isFetchingNextPage.value"
      @next="tracked.fetchNextPage()"
    />
  </div>
</template>
