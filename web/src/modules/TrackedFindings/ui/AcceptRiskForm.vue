<script setup lang="ts">
import { computed, ref, watch } from 'vue'

import { idempotencyKey } from '@/modules/Api'
import { Button, ErrorNotice, Label, Textarea } from '@/modules/Ui'

import { useAcceptTrackedRisk } from '../queries'

const props = defineProps<{ trackedFindingId: number }>()

const reason = ref('')
const key = ref(idempotencyKey())
const mutation = useAcceptTrackedRisk(computed(() => props.trackedFindingId))
const body = computed(() => ({ reason: reason.value.trim() }))

watch(
  () => body.value.reason,
  () => (key.value = idempotencyKey()),
)

function send() {
  mutation.mutate(
    { body: body.value, key: key.value },
    {
      onSuccess: () => {
        reason.value = ''
        key.value = idempotencyKey()
      },
    },
  )
}
</script>

<template>
  <form class="space-y-3" @submit.prevent="send">
    <div class="space-y-1">
      <Label for="accept-risk-reason">Why this risk is accepted</Label>
      <Textarea id="accept-risk-reason" v-model="reason" required rows="3" />
    </div>
    <p class="text-xs text-muted-foreground">
      Marks the record as accepted risk, distinct from a verified fix.
    </p>
    <Button type="submit" :disabled="mutation.isPending.value || !body.reason">
      Accept risk
    </Button>
    <ErrorNotice v-if="mutation.error.value" :error="mutation.error.value" title="Not recorded" />
  </form>
</template>
