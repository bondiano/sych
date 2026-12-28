<script setup lang="ts">
import { computed, ref, watch } from 'vue'

import { counted } from '@/common/utilities/counted'
import { formatTime } from '@/common/utilities/formatTime'
import { idempotencyKey, type Schemas } from '@/modules/Api'
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Button,
  ErrorNotice,
  Input,
  Label,
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableHead,
  TableHeader,
  TableRow,
} from '@/modules/Ui'

import { useDrainWorker, useRevokeWorker } from '../queries'
import RuntimeStatusBadge from './RuntimeStatusBadge.vue'

const props = defineProps<{ workers: Schemas['WorkerRegistration'][] }>()

const drain = useDrainWorker()
const revoke = useRevokeWorker()

const revokingId = ref<string | null>(null)
const revokeReason = ref('')
const revokeKey = ref(idempotencyKey())
const lastRevoked = ref<Schemas['RevokeWorkerResponse']>()

const revokingWorker = computed(() =>
  props.workers.find((w) => w.worker_id === revokingId.value && w.status !== 'REVOKED'),
)

watch(
  () => `${revokingId.value ?? ''}\0${revokeReason.value.trim()}`,
  () => (revokeKey.value = idempotencyKey()),
)

function startRevoke(workerId: string) {
  lastRevoked.value = undefined
  revokingId.value = workerId
  revokeReason.value = ''
  revoke.reset()
}

function cancelRevoke() {
  revokingId.value = null
  revokeReason.value = ''
  revoke.reset()
}

function confirmRevoke() {
  const target = revokingWorker.value
  const reason = revokeReason.value.trim()
  if (!target || !reason) return
  revoke.mutate(
    { workerId: target.worker_id, body: { reason }, key: revokeKey.value },
    {
      onSuccess: (data) => {
        lastRevoked.value = data
        revokingId.value = null
        revokeReason.value = ''
        revokeKey.value = idempotencyKey()
      },
    },
  )
}

function drainWorker(workerId: string) {
  drain.mutate({ workerId, body: {} })
}
</script>

<template>
  <div class="space-y-3">
    <ErrorNotice v-if="drain.error.value" :error="drain.error.value" title="Worker not drained" />
    <ErrorNotice v-if="revoke.error.value" :error="revoke.error.value" title="Worker not revoked" />
    <Alert v-if="lastRevoked">
      <AlertTitle>Worker {{ lastRevoked.worker.name }} revoked</AlertTitle>
      <AlertDescription class="flex flex-wrap items-center justify-between gap-2">
        <span>
          Credentials invalidated and
          {{ counted(lastRevoked.reclaimed_assignments, 'active assignment') }} reclaimed.
        </span>
        <Button type="button" variant="ghost" size="sm" @click="lastRevoked = undefined">
          Dismiss
        </Button>
      </AlertDescription>
    </Alert>

    <form
      v-if="revokingWorker"
      class="space-y-3 rounded-lg border p-4"
      @submit.prevent="confirmRevoke"
    >
      <div class="space-y-1">
        <p class="text-sm font-medium">
          Revoke worker <span class="font-mono">{{ revokingWorker.name }}</span>
        </p>
        <p class="text-xs text-muted-foreground">
          Revocation is permanent: the worker's token is rejected immediately and any active leases
          are reclaimed.
        </p>
      </div>
      <div class="space-y-1">
        <Label for="revoke-worker-reason">Reason</Label>
        <Input
          id="revoke-worker-reason"
          v-model="revokeReason"
          required
          placeholder="host decommissioned or token rotated"
        />
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <Button
          type="submit"
          variant="destructive"
          size="sm"
          :disabled="revoke.isPending.value || !revokeReason.trim()"
        >
          Confirm revoke
        </Button>
        <Button type="button" variant="outline" size="sm" @click="cancelRevoke">Cancel</Button>
      </div>
    </form>

    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>Worker</TableHead>
          <TableHead>Status</TableHead>
          <TableHead>Profiles &amp; platforms</TableHead>
          <TableHead class="text-right">Capacity</TableHead>
          <TableHead>Last heartbeat</TableHead>
          <TableHead />
        </TableRow>
      </TableHeader>
      <TableBody>
        <TableEmpty v-if="!workers.length" :colspan="6">
          No remote execution workers are registered.
        </TableEmpty>
        <TableRow v-for="w in workers" :key="w.worker_id">
          <TableCell>
            <div class="font-medium">{{ w.name }}</div>
            <div class="font-mono text-xs text-muted-foreground" :title="w.worker_id">
              {{ w.worker_id.slice(0, 8) }} · by {{ w.created_by }}
            </div>
          </TableCell>
          <TableCell>
            <RuntimeStatusBadge :value="w.status" />
            <div v-if="w.revoked_at != null" class="text-xs text-muted-foreground">
              {{ formatTime(w.revoked_at) }}
              <template v-if="w.revoked_by"> by {{ w.revoked_by }}</template>
              <template v-if="w.revoked_reason"> · {{ w.revoked_reason }}</template>
            </div>
          </TableCell>
          <TableCell class="whitespace-normal">
            <div class="font-mono text-xs">{{ w.profiles.join(', ') }}</div>
            <div class="text-xs text-muted-foreground">{{ w.platforms.join(', ') }}</div>
          </TableCell>
          <TableCell class="text-right tabular-nums">{{ w.capacity }}</TableCell>
          <TableCell class="text-muted-foreground">
            <div>{{ formatTime(w.last_heartbeat_at) }}</div>
            <div class="text-xs">registered {{ formatTime(w.created_at) }}</div>
          </TableCell>
          <TableCell class="text-right">
            <div class="flex justify-end gap-2">
              <Button
                v-if="w.status === 'ACTIVE'"
                type="button"
                variant="outline"
                size="sm"
                :disabled="drain.isPending.value"
                @click="drainWorker(w.worker_id)"
              >
                Drain
              </Button>
              <Button
                v-if="w.status !== 'REVOKED'"
                type="button"
                variant="destructive"
                size="sm"
                :disabled="revoke.isPending.value"
                @click="startRevoke(w.worker_id)"
              >
                Revoke
              </Button>
            </div>
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>
  </div>
</template>
