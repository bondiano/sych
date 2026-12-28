<script setup lang="ts">
import { computed, ref, watch } from 'vue'

import { idempotencyKey, type Schemas } from '@/modules/Api'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  ErrorNotice,
  Input,
  Label,
} from '@/modules/Ui'

import { useRegisterWorker } from '../queries'

const emit = defineEmits<{ close: [] }>()

const name = ref('')
const profilesRaw = ref('')
const platformsRaw = ref('')
const capacityRaw = ref('1')
const key = ref(idempotencyKey())
const register = useRegisterWorker()
const created = ref<Schemas['RegisterWorkerResponse']>()
const copied = ref<'yes' | 'failed' | undefined>()

const parseList = (raw: string) => [
  ...new Set(
    raw
      .split(/[\n,]/)
      .map((item) => item.trim())
      .filter(Boolean),
  ),
]

const profiles = computed(() => parseList(profilesRaw.value))
const platforms = computed(() => parseList(platformsRaw.value))
const capacity = computed(() => {
  const trimmed = String(capacityRaw.value).trim()
  if (!/^\d+$/.test(trimmed)) return null
  const value = Number(trimmed)
  return Number.isInteger(value) && value >= 1 && value <= 4_294_967_295 ? value : null
})

const ready = computed(
  () => name.value.trim() !== '' && profiles.value.length > 0 && capacity.value !== null,
)

const body = computed<Schemas['RegisterWorkerRequest']>(() => ({
  name: name.value.trim(),
  profiles: profiles.value,
  platforms: platforms.value,
  capacity: capacity.value ?? 0,
}))

// Changed content is a new request; retrying the same content, whitespace aside, replays the first.
watch(
  () => JSON.stringify(body.value),
  () => (key.value = idempotencyKey()),
)

function send() {
  if (!ready.value) return
  register.mutate(
    { body: body.value, key: key.value },
    {
      onSuccess: (data) => {
        created.value = data
        copied.value = undefined
        name.value = ''
        profilesRaw.value = ''
        platformsRaw.value = ''
        capacityRaw.value = '1'
        key.value = idempotencyKey()
      },
    },
  )
}

async function copyToken() {
  if (!created.value) return
  // Without a secure context there is no clipboard; the token stays selectable below.
  try {
    await navigator.clipboard.writeText(created.value.token)
    copied.value = 'yes'
  } catch {
    copied.value = 'failed'
  }
}

function dismissToken() {
  created.value = undefined
  copied.value = undefined
}
</script>

<template>
  <Card>
    <CardHeader>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <CardTitle class="text-base">Register execution worker</CardTitle>
        <Button v-if="!created" type="button" variant="ghost" size="sm" @click="emit('close')">
          Close
        </Button>
      </div>
      <CardDescription>
        Issues a one-time bearer token for an isolated worker. The server stores only its SHA-256
        hash.
      </CardDescription>
    </CardHeader>
    <CardContent class="space-y-4">
      <Alert v-if="created">
        <AlertTitle>Worker {{ created.worker.name }} registered</AlertTitle>
        <AlertDescription class="space-y-2">
          <p>
            Copy this bearer token now. It is shown once and cannot be retrieved again after you
            dismiss this notice.
          </p>
          <pre
            class="overflow-x-auto rounded-lg border bg-muted p-2 font-mono text-xs select-all"
            >{{ created.token }}</pre>
          <div class="flex flex-wrap items-center gap-2">
            <Button type="button" variant="outline" size="sm" @click="copyToken">
              {{
                copied === 'yes'
                  ? 'Copied'
                  : copied === 'failed'
                    ? 'Select the token to copy'
                    : 'Copy token'
              }}
            </Button>
            <Button type="button" variant="ghost" size="sm" @click="dismissToken">
              I have copied it
            </Button>
          </div>
        </AlertDescription>
      </Alert>

      <form class="space-y-3" @submit.prevent="send">
        <div class="grid gap-3 sm:grid-cols-2">
          <div class="space-y-1">
            <Label for="worker-name">Name</Label>
            <Input id="worker-name" v-model="name" required placeholder="ci-runner-01" />
          </div>
          <div class="space-y-1">
            <Label for="worker-capacity">Capacity</Label>
            <Input
              id="worker-capacity"
              v-model="capacityRaw"
              type="number"
              min="1"
              step="1"
              required
            />
          </div>
          <div class="space-y-1">
            <Label for="worker-profiles">Profiles (comma-separated)</Label>
            <Input
              id="worker-profiles"
              v-model="profilesRaw"
              required
              placeholder="rust-tests, browser-smoke"
            />
          </div>
          <div class="space-y-1">
            <Label for="worker-platforms">Platforms (optional, defaults to linux/amd64)</Label>
            <Input id="worker-platforms" v-model="platformsRaw" placeholder="linux/amd64" />
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-2">
          <Button type="submit" size="sm" :disabled="register.isPending.value || !ready">
            Register worker
          </Button>
        </div>
        <ErrorNotice
          v-if="register.error.value"
          :error="register.error.value"
          title="Worker not registered"
        />
      </form>
    </CardContent>
  </Card>
</template>
