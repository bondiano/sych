<script setup lang="ts">
import { computed } from 'vue'

import { Badge, statusLabel } from '@/modules/Ui'

const props = defineProps<{ value: string }>()

const TONES = new Map<string, string>([
  ['ACTIVE', 'bg-emerald-100 text-emerald-900 dark:bg-emerald-950 dark:text-emerald-200'],
  ['READY', 'bg-emerald-100 text-emerald-900 dark:bg-emerald-950 dark:text-emerald-200'],
  ['ACCEPTED', 'bg-emerald-100 text-emerald-900 dark:bg-emerald-950 dark:text-emerald-200'],
  ['DRAINING', 'bg-amber-100 text-amber-900 dark:bg-amber-950 dark:text-amber-200'],
  ['FAILED', 'bg-red-100 text-red-900 dark:bg-red-950 dark:text-red-200'],
  ['REVOKED', 'bg-muted text-muted-foreground'],
  ['INVALIDATED', 'bg-muted text-muted-foreground'],
  ['EXPIRED', 'bg-muted text-muted-foreground'],
  ['CANCELLED', 'bg-muted text-muted-foreground'],
])

const toneClass = computed(() => TONES.get(props.value))
</script>

<template>
  <Badge variant="secondary" :class="['font-normal', toneClass]">{{ statusLabel(value) }}</Badge>
</template>
