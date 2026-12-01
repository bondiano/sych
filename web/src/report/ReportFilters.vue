<script setup lang="ts">
import { ChevronDown, Search, SlidersHorizontal, X } from '@lucide/vue'
import { computed, ref, useId } from 'vue'

import type { Schemas } from '@/modules/Api'
import { categoryLabel, strings, type Lang } from '@/modules/Runs'
import { Button, statusLabel } from '@/modules/Ui'

const SEVERITIES: Schemas['Severity'][] = ['CRITICAL', 'HIGH', 'MEDIUM', 'LOW', 'INFO']
const CATEGORIES: Schemas['FindingCategory'][] = ['DEFECT', 'RULE_VIOLATION', 'IMPROVEMENT', 'NIT']

const props = defineProps<{
  severity: Schemas['Severity'] | ''
  category: Schemas['FindingCategory'] | ''
  fileQuery: string
  language?: Lang
}>()

const emit = defineEmits<{
  'update:severity': [value: Schemas['Severity'] | '']
  'update:category': [value: Schemas['FindingCategory'] | '']
  'update:fileQuery': [value: string]
  reset: []
}>()

const t = computed(() => strings(props.language))
const panelId = useId()
const open = ref(false)
const activeCount = computed(
  () =>
    Number(props.severity !== '') +
    Number(props.category !== '') +
    Number(props.fileQuery.trim() !== ''),
)
const hasActive = computed(() => activeCount.value > 0)

function onSeverity(event: Event) {
  const value = (event.target as HTMLSelectElement).value as Schemas['Severity'] | ''
  emit('update:severity', value)
}

function onCategory(event: Event) {
  const value = (event.target as HTMLSelectElement).value as Schemas['FindingCategory'] | ''
  emit('update:category', value)
}

function onFile(event: Event) {
  emit('update:fileQuery', (event.target as HTMLInputElement).value)
}
</script>

<template>
  <div class="report-filters print:hidden">
    <button
      type="button"
      class="inline-flex h-11 items-center gap-2 rounded-sm border border-border bg-secondary px-3 text-sm font-medium text-secondary-foreground lg:hidden"
      :aria-expanded="open"
      :aria-controls="panelId"
      @click="open = !open"
    >
      <SlidersHorizontal class="size-4 shrink-0" aria-hidden="true" />
      <span>{{ t.filters }}</span>
      <span
        v-if="hasActive"
        class="inline-flex min-w-5 items-center justify-center rounded-full bg-foreground px-1.5 font-mono text-[11px] text-background tabular-nums"
      >
        {{ activeCount }}
      </span>
      <ChevronDown
        class="ml-auto size-4 shrink-0 transition-transform"
        :class="open ? 'rotate-180' : undefined"
        aria-hidden="true"
      />
    </button>

    <div
      :id="panelId"
      role="group"
      :aria-label="t.filters"
      class="mt-2 gap-2 lg:mt-0 lg:flex lg:flex-wrap lg:items-center"
      :class="open ? 'grid sm:grid-cols-2' : 'hidden lg:flex'"
    >
      <label class="filter-field">
        <span class="sr-only">{{ t.filterSeverity }}</span>
        <span class="filter-prefix" aria-hidden="true">{{ t.filterSeverity }}</span>
        <span class="filter-select">
          <select
            :value="severity"
            :aria-label="t.filterSeverity"
            class="filter-select-input"
            @change="onSeverity"
          >
            <option value="">{{ t.allSeverities }}</option>
            <option v-for="s in SEVERITIES" :key="s" :value="s">{{ statusLabel(s) }}</option>
          </select>
          <ChevronDown class="filter-chevron" aria-hidden="true" />
        </span>
      </label>

      <label class="filter-field">
        <span class="sr-only">{{ t.filterCategory }}</span>
        <span class="filter-prefix" aria-hidden="true">{{ t.filterCategory }}</span>
        <span class="filter-select">
          <select
            :value="category"
            :aria-label="t.filterCategory"
            class="filter-select-input"
            @change="onCategory"
          >
            <option value="">{{ t.allCategories }}</option>
            <option v-for="c in CATEGORIES" :key="c" :value="c">
              {{ categoryLabel(c, language) }}
            </option>
          </select>
          <ChevronDown class="filter-chevron" aria-hidden="true" />
        </span>
      </label>

      <label class="filter-field lg:max-w-sm lg:min-w-56 lg:flex-1">
        <span class="sr-only">{{ t.filterFilePlaceholder }}</span>
        <Search class="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
        <input
          type="search"
          :value="fileQuery"
          :placeholder="t.filterFilePlaceholder"
          :aria-label="t.filterFilePlaceholder"
          class="h-full min-w-0 flex-1 bg-transparent font-mono text-xs text-foreground placeholder:font-sans placeholder:text-muted-foreground focus:outline-none"
          @input="onFile"
        />
      </label>

      <Button
        v-if="hasActive"
        variant="ghost"
        size="sm"
        type="button"
        class="h-11 w-full justify-start lg:h-9 lg:w-auto"
        @click="emit('reset')"
      >
        <X class="size-3.5" aria-hidden="true" />
        {{ t.clearFilters }}
      </Button>
    </div>
  </div>
</template>

<style scoped>
.report-filters {
  min-width: 0;
}

.filter-field {
  display: flex;
  min-width: 0;
  height: 2.75rem;
  align-items: center;
  gap: 0.375rem;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: color-mix(in oklab, var(--secondary) 65%, var(--card));
  padding-inline: 0.625rem;
}

.filter-prefix {
  flex: none;
  color: var(--muted-foreground);
  font-size: 0.75rem;
  white-space: nowrap;
}

.filter-select {
  position: relative;
  display: flex;
  min-width: 0;
  flex: 1;
  align-items: center;
}

.filter-select-input {
  width: 100%;
  min-width: 0;
  height: 100%;
  appearance: none;
  background: transparent;
  padding-inline-end: 1.125rem;
  color: var(--foreground);
  font-size: 0.8125rem;
}

.filter-select-input option {
  background: var(--card);
  color: var(--foreground);
}

.filter-chevron {
  position: absolute;
  right: 0;
  width: 0.875rem;
  height: 0.875rem;
  color: var(--muted-foreground);
  pointer-events: none;
}

@media (min-width: 64rem) {
  .filter-field {
    height: 2.25rem;
  }
}
</style>
