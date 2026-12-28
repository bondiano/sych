<script setup lang="ts">
import { onBeforeUnmount, ref } from 'vue'

import type { Schemas } from '@/modules/Api'
import {
  Button,
  ErrorNotice,
  StatusBadge,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from '@/modules/Ui'

import { fetchBrowserArtifact, type BrowserArtifactPayload } from '../queries'
import { safeText } from '../report'
import { formatBytes, formatTextPreview, isPreviewableArtifact } from '../runtimeFormat'
import RuntimeObservationsView from './RuntimeObservationsView.vue'

const props = withDefaults(
  defineProps<{
    runId: string
    runtime: Schemas['RunRuntime']
    loadArtifact?: (runId: string, artifactId: string) => Promise<BrowserArtifactPayload>
  }>(),
  {
    loadArtifact: fetchBrowserArtifact,
  },
)

type ActivePreview =
  | { artifactId: string; kind: 'image'; objectUrl: string; contentType: string }
  | { artifactId: string; kind: 'text'; text: string; truncated: boolean; contentType: string }

const preview = ref<ActivePreview | null>(null)
const busyArtifactId = ref<string | null>(null)
const artifactError = ref<unknown>(null)

function clearPreview() {
  if (preview.value?.kind === 'image') {
    URL.revokeObjectURL(preview.value.objectUrl)
  }
  preview.value = null
}

onBeforeUnmount(clearPreview)

async function openPreview(artifact: Schemas['RunBrowserArtifact']) {
  const kind = isPreviewableArtifact(artifact.content_type)
  if (!kind || !artifact.available) return
  if (preview.value?.artifactId === artifact.artifact_id) {
    clearPreview()
    return
  }

  artifactError.value = null
  busyArtifactId.value = artifact.artifact_id
  try {
    const payload = await props.loadArtifact(props.runId, artifact.artifact_id)
    clearPreview()
    if (kind === 'image') {
      preview.value = {
        artifactId: artifact.artifact_id,
        kind: 'image',
        objectUrl: URL.createObjectURL(payload.blob),
        contentType: payload.contentType,
      }
    } else {
      const raw = await payload.blob.text()
      const formatted = formatTextPreview(raw, payload.contentType || artifact.content_type)
      preview.value = {
        artifactId: artifact.artifact_id,
        kind: 'text',
        text: formatted.text,
        truncated: formatted.truncated,
        contentType: payload.contentType,
      }
    }
  } catch (err) {
    artifactError.value = err
  } finally {
    busyArtifactId.value = null
  }
}

async function downloadArtifact(artifact: Schemas['RunBrowserArtifact']) {
  if (!artifact.available) return
  artifactError.value = null
  busyArtifactId.value = artifact.artifact_id
  try {
    const payload = await props.loadArtifact(props.runId, artifact.artifact_id)
    const url = URL.createObjectURL(payload.blob)
    const link = document.createElement('a')
    link.href = url
    link.download = artifact.artifact_id
    link.rel = 'noopener'
    document.body.appendChild(link)
    link.click()
    link.remove()
    setTimeout(() => URL.revokeObjectURL(url), 0)
  } catch (err) {
    artifactError.value = err
  } finally {
    busyArtifactId.value = null
  }
}
</script>

<template>
  <div class="space-y-6">
    <p
      v-if="!runtime.facts_available"
      class="rounded-md border border-dashed px-3 py-2 text-sm text-muted-foreground"
    >
      Runtime comparison and stability facts were pruned by retention and are no longer stored for
      this run.
    </p>

    <RuntimeObservationsView
      v-if="runtime.decisions.length || runtime.comparisons.length"
      :decisions="runtime.decisions"
      :comparisons="runtime.comparisons"
    />

    <section v-if="runtime.browser_artifacts.length" class="space-y-3">
      <h3 class="font-medium">Browser artifacts</h3>
      <ErrorNotice v-if="artifactError" :error="artifactError" />
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>Artifact</TableHead>
            <TableHead>Type</TableHead>
            <TableHead>Size</TableHead>
            <TableHead>Status</TableHead>
            <TableHead class="text-right">Actions</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="a in runtime.browser_artifacts" :key="a.artifact_id">
            <TableCell class="font-mono text-xs break-all">{{ safeText(a.artifact_id) }}</TableCell>
            <TableCell class="font-mono text-xs text-muted-foreground">
              {{ safeText(a.content_type) }}
            </TableCell>
            <TableCell class="text-xs tabular-nums">{{ formatBytes(a.size_bytes) }}</TableCell>
            <TableCell>
              <StatusBadge :value="a.available ? 'COMPLETED' : 'EXPIRED'" />
            </TableCell>
            <TableCell class="text-right">
              <div class="flex justify-end gap-2">
                <Button
                  v-if="isPreviewableArtifact(a.content_type)"
                  size="sm"
                  variant="outline"
                  :disabled="!a.available || busyArtifactId === a.artifact_id"
                  @click="openPreview(a)"
                >
                  {{ preview?.artifactId === a.artifact_id ? 'Hide' : 'Preview' }}
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  :disabled="!a.available || busyArtifactId === a.artifact_id"
                  @click="downloadArtifact(a)"
                >
                  Download
                </Button>
              </div>
            </TableCell>
          </TableRow>
        </TableBody>
      </Table>

      <div v-if="preview" class="space-y-2 rounded-lg border bg-card p-4">
        <div class="flex items-center justify-between gap-2 text-xs">
          <span class="font-mono font-medium">{{ safeText(preview.artifactId) }}</span>
          <Button size="sm" variant="ghost" @click="clearPreview">Close</Button>
        </div>
        <img
          v-if="preview.kind === 'image'"
          :src="preview.objectUrl"
          :alt="`Browser artifact ${safeText(preview.artifactId)}`"
          class="max-h-[32rem] max-w-full rounded border object-contain"
        />
        <template v-else>
          <p v-if="preview.truncated" class="text-xs text-muted-foreground">
            Showing first 64 KiB; download the artifact to inspect the full text.
          </p>
          <pre class="max-h-96 overflow-auto rounded bg-muted/40 p-3 text-xs">{{
            preview.text
          }}</pre>
        </template>
      </div>
    </section>
  </div>
</template>
