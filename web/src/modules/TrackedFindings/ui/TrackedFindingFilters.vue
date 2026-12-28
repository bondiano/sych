<script setup lang="ts">
import {
  Input,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  statusLabel,
} from '@/modules/Ui'

const state = defineModel<string>('state')
const severity = defineModel<string>('severity')
const targetBranch = defineModel<string>('targetBranch')
const path = defineModel<string>('path')

const ANY = 'any'
const STATES = ['OPEN', 'RESOLVED', 'OBSOLETE', 'ACCEPTED_RISK']
const SEVERITIES = ['CRITICAL', 'HIGH', 'MEDIUM', 'LOW', 'INFO']
const pick = (value: unknown) => (value === ANY || typeof value !== 'string' ? undefined : value)
const text = (value: string | number) => {
  const trimmed = String(value).trim()
  return trimmed.length ? trimmed : undefined
}
</script>

<template>
  <div class="flex flex-wrap gap-3">
    <Select :model-value="state ?? ANY" @update:model-value="state = pick($event)">
      <SelectTrigger class="w-40" aria-label="State"><SelectValue /></SelectTrigger>
      <SelectContent>
        <SelectItem :value="ANY">Any state</SelectItem>
        <SelectItem v-for="s in STATES" :key="s" :value="s">{{ statusLabel(s) }}</SelectItem>
      </SelectContent>
    </Select>
    <Select :model-value="severity ?? ANY" @update:model-value="severity = pick($event)">
      <SelectTrigger class="w-40" aria-label="Severity"><SelectValue /></SelectTrigger>
      <SelectContent>
        <SelectItem :value="ANY">Any severity</SelectItem>
        <SelectItem v-for="s in SEVERITIES" :key="s" :value="s">{{ statusLabel(s) }}</SelectItem>
      </SelectContent>
    </Select>
    <Input
      :model-value="targetBranch ?? ''"
      class="w-36"
      aria-label="Target branch"
      placeholder="Branch (e.g. main)"
      @update:model-value="targetBranch = text($event)"
    />
    <Input
      :model-value="path ?? ''"
      class="w-48"
      aria-label="Path filter"
      placeholder="Filter by path"
      @update:model-value="path = text($event)"
    />
  </div>
</template>
