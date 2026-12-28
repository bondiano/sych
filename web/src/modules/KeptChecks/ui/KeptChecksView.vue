<script setup lang="ts">
import { computed } from 'vue'

import { ErrorNotice, Skeleton } from '@/modules/Ui'

import { type KeptCheckStateFilter, useKeptChecks } from '../queries'
import CreateKeptCheckForm from './CreateKeptCheckForm.vue'
import KeptCheckCard from './KeptCheckCard.vue'

const props = defineProps<{
  repositoryId: number | undefined
  state: KeptCheckStateFilter | undefined
  canMaintain: boolean
}>()

const checks = useKeptChecks(
  computed(() => props.repositoryId),
  computed(() => props.state),
)
const items = computed(() => checks.data.value?.items ?? [])
const emptyMessage = computed(() => {
  if (props.state === 'ACTIVE') return 'No active kept checks for this repository.'
  if (props.state === 'RETIRED') return 'No retired kept checks for this repository.'
  return 'No kept checks for this repository.'
})
</script>

<template>
  <p v-if="repositoryId === undefined" class="text-sm text-muted-foreground">
    Choose a repository.
  </p>
  <div v-else class="space-y-4">
    <details v-if="canMaintain">
      <summary class="cursor-pointer text-sm text-muted-foreground">
        Save a kept check from a run
      </summary>
      <div class="mt-3">
        <CreateKeptCheckForm :key="repositoryId" :repository-id="repositoryId" />
      </div>
    </details>

    <ErrorNotice
      v-if="checks.error.value"
      :error="checks.error.value"
      title="No kept checks to show"
    />
    <Skeleton v-else-if="!checks.data.value" class="h-40 w-full" />
    <p v-else-if="!items.length" class="text-sm text-muted-foreground">{{ emptyMessage }}</p>
    <div v-else class="space-y-3">
      <KeptCheckCard
        v-for="check in items"
        :key="check.check_id"
        :check="check"
        :can-retire="canMaintain"
      />
    </div>
  </div>
</template>
