<script setup lang="ts">
import { computed } from 'vue'

import { useQueryParam } from '@/common/composables/useQueryParam'
import { toId } from '@/common/utilities/toId'
import { KEPT_CHECK_STATE_OPTIONS, KeptChecksView, parseKeptCheckState } from '@/modules/KeptChecks'
import { can, RepositorySelect, useMe } from '@/modules/Session'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/modules/Ui'

const repository = useQueryParam('repository')
const state = useQueryParam('state')
const { data: me } = useMe()

const repositoryId = computed(() => toId(repository.value))
const stateFilter = computed(() => parseKeptCheckState(state.value))
const canMaintain = computed(
  () => repositoryId.value !== undefined && can(me.value, 'maintainer', repositoryId.value),
)

// A select item cannot carry an empty value, so "all" clears the state filter.
const ALL = 'all'
const selectedState = computed(() => stateFilter.value?.toLowerCase() ?? ALL)
const pickState = (value: unknown) =>
  value === ALL || typeof value !== 'string' ? undefined : value
</script>

<template>
  <div class="space-y-6">
    <div class="flex flex-wrap items-center gap-3">
      <h1 class="mr-auto text-xl font-semibold">Kept checks</h1>
      <RepositorySelect v-model="repository" />
      <Select :model-value="selectedState" @update:model-value="state = pickState($event)">
        <SelectTrigger class="w-40" aria-label="State"><SelectValue /></SelectTrigger>
        <SelectContent>
          <SelectItem :value="ALL">All states</SelectItem>
          <SelectItem
            v-for="option in KEPT_CHECK_STATE_OPTIONS"
            :key="option.value"
            :value="option.value"
          >
            {{ option.label }}
          </SelectItem>
        </SelectContent>
      </Select>
    </div>
    <p class="text-sm text-muted-foreground">
      Confirmed executed regression scenarios saved via <span class="font-mono">/sych keep</span> or
      the API and replayed on future pull requests that touch their scope paths.
    </p>
    <KeptChecksView
      :repository-id="repositoryId"
      :state="stateFilter"
      :can-maintain="canMaintain"
    />
  </div>
</template>
