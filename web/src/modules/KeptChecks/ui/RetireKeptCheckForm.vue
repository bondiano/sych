<script setup lang="ts">
import { computed, ref, watch } from 'vue'

import { idempotencyKey } from '@/modules/Api'
import { Button, ErrorNotice, Label, Textarea } from '@/modules/Ui'

import { useRetireKeptCheck } from '../queries'

const props = defineProps<{ checkId: string }>()
const emit = defineEmits<{ cancel: []; retired: [] }>()

const reason = ref('')
const key = ref(idempotencyKey())
const retire = useRetireKeptCheck()
const trimmed = computed(() => reason.value.trim())
const inputId = computed(() => `retire-reason-${props.checkId}`)

// Changed check or reason is a new request; retrying the same trimmed reason replays the first.
watch([() => props.checkId, trimmed], () => {
  key.value = idempotencyKey()
})

function submit() {
  if (retire.isPending.value || !trimmed.value) return
  retire.mutate(
    { checkId: props.checkId, body: { reason: trimmed.value }, key: key.value },
    {
      onSuccess: () => {
        reason.value = ''
        key.value = idempotencyKey()
        emit('retired')
      },
    },
  )
}
</script>

<template>
  <form class="space-y-2 rounded-md border p-3" @submit.prevent="submit">
    <p class="text-xs text-muted-foreground">
      Retiring stops Sych from replaying this scenario on future pull requests. The check stays
      visible in history with your audit reason.
    </p>
    <div class="space-y-1">
      <Label :for="inputId">Reason for retiring</Label>
      <Textarea
        :id="inputId"
        v-model="reason"
        required
        rows="2"
        placeholder="e.g. Behaviour intentionally changed in PR #412"
      />
    </div>
    <div class="flex flex-wrap items-center gap-2">
      <Button
        type="submit"
        variant="destructive"
        size="sm"
        :disabled="retire.isPending.value || !trimmed"
      >
        Confirm retire
      </Button>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        :disabled="retire.isPending.value"
        @click="emit('cancel')"
      >
        Cancel
      </Button>
    </div>
    <ErrorNotice v-if="retire.error.value" :error="retire.error.value" title="Not retired" />
  </form>
</template>
