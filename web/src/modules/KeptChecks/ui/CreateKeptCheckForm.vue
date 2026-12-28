<script setup lang="ts">
import { computed, ref, watch } from 'vue'

import { idempotencyKey, type Schemas } from '@/modules/Api'
import { Button, ErrorNotice, Input, Label, Textarea } from '@/modules/Ui'

import { useCreateKeptCheck } from '../queries'

const props = defineProps<{ repositoryId: number }>()

const runId = ref('')
const findingId = ref('')
const scopeText = ref('')
const key = ref(idempotencyKey())
const saved = ref<'created' | 'deduplicated' | undefined>()
const create = useCreateKeptCheck()

const body = computed<Schemas['CreateKeptCheckRequest']>(() => {
  const scope = scopeText.value
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
  return {
    run_id: runId.value.trim(),
    finding_id: findingId.value.trim(),
    ...(scope.length ? { scope_paths: scope } : {}),
  }
})

const valid = computed(() => Boolean(body.value.run_id && body.value.finding_id))

// Changed payload is a new request; retrying the same normalized payload reuses the key.
watch(
  () => JSON.stringify({ repositoryId: props.repositoryId, body: body.value }),
  () => {
    key.value = idempotencyKey()
    if (body.value.run_id || body.value.finding_id) {
      saved.value = undefined
    }
  },
)

function submit() {
  if (create.isPending.value || !valid.value) return
  saved.value = undefined
  create.mutate(
    { repositoryId: props.repositoryId, body: body.value, key: key.value },
    {
      onSuccess: (response) => {
        saved.value = response.deduplicated ? 'deduplicated' : 'created'
        runId.value = ''
        findingId.value = ''
        scopeText.value = ''
        key.value = idempotencyKey()
      },
    },
  )
}
</script>

<template>
  <form class="space-y-3 rounded-lg border p-4" @submit.prevent="submit">
    <p class="text-xs text-muted-foreground">
      Persist a confirmed executed regression finding from a completed run of this repository.
    </p>
    <div class="grid gap-3 sm:grid-cols-2">
      <div class="space-y-1">
        <Label for="kept-check-run-id">Run ID</Label>
        <Input
          id="kept-check-run-id"
          v-model="runId"
          required
          class="font-mono text-xs"
          placeholder="01950000-0000-7000-8000-000000000001"
        />
      </div>
      <div class="space-y-1">
        <Label for="kept-check-finding-id">Finding ID</Label>
        <Input
          id="kept-check-finding-id"
          v-model="findingId"
          required
          class="font-mono text-xs"
          placeholder="01950000-0000-7000-8000-000000000002"
        />
      </div>
    </div>
    <div class="space-y-1">
      <Label for="kept-check-scope">Scope paths (optional, one glob per line)</Label>
      <Textarea
        id="kept-check-scope"
        v-model="scopeText"
        rows="2"
        class="font-mono text-xs"
        placeholder="src/orders/**"
      />
    </div>
    <div class="flex flex-wrap items-center gap-3">
      <Button type="submit" size="sm" :disabled="create.isPending.value || !valid">
        Save kept check
      </Button>
      <span v-if="saved === 'created'" class="text-xs text-muted-foreground">
        Kept check saved.
      </span>
      <span v-else-if="saved === 'deduplicated'" class="text-xs text-muted-foreground">
        An equivalent active check already exists and was reused.
      </span>
    </div>
    <ErrorNotice v-if="create.error.value" :error="create.error.value" title="Not saved" />
  </form>
</template>
