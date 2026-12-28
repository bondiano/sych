<script setup lang="ts" generic="T extends string | number = string">
import { computed, shallowRef, type HTMLAttributes } from 'vue'
import { cn } from 'cn'

const props = defineProps<{
  class?: HTMLAttributes['class']
  defaultValue?: T
  modelValue?: T
}>()

const emits = defineEmits<{
  (e: 'update:modelValue', payload: T): void
}>()

const local = shallowRef<T | undefined>(props.defaultValue)
const modelValue = computed({
  get: () => props.modelValue ?? local.value,
  set: (value: T | undefined) => {
    local.value = value
    if (value !== undefined) {
      emits('update:modelValue', value)
    }
  },
})
</script>

<template>
  <textarea
    v-model="modelValue"
    data-slot="textarea"
    :class="
      cn(
        'flex field-sizing-content min-h-16 w-full rounded-lg border border-input bg-transparent px-2.5 py-2 text-base transition-colors outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:bg-input/50 disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 md:text-sm dark:bg-input/30 dark:disabled:bg-input/80 dark:aria-invalid:border-destructive/50 dark:aria-invalid:ring-destructive/40',
        props.class,
      )
    "
  />
</template>
