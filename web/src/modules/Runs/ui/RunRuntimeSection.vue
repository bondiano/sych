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
  statusLabel,
} from '@/modules/Ui'

import { fetchBrowserArtifact, type BrowserArtifactPayload } from '../queries'
import { hex, safeText } from '../report'
import {
  formatBytes,
  formatDurationMs,
  formatScalarDiff,
  formatTextPreview,
  identityLabel,
  isPreviewableArtifact,
  verdictReason,
  verdictStatus,
} from '../runtimeFormat'
import ProseText from './ProseText.vue'
import RunDisclosure from './RunDisclosure.vue'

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

    <section v-if="runtime.decisions.length" class="space-y-3">
      <h3 class="font-medium">Stability classification</h3>
      <div class="divide-y rounded-lg border bg-card">
        <article
          v-for="(d, idx) in runtime.decisions"
          :key="`decision-${idx}`"
          class="space-y-2 p-4 text-sm"
        >
          <div class="flex flex-wrap items-center gap-2">
            <StatusBadge :value="verdictStatus(d.verdict)" />
            <StatusBadge v-if="verdictReason(d.verdict)" :value="verdictReason(d.verdict)" />
            <span class="font-mono text-xs font-medium">
              {{ identityLabel(d.base_identity, d.head_identity) }}
            </span>
            <span class="ml-auto text-xs text-muted-foreground tabular-nums">
              base {{ d.base_attempts }}× · head {{ d.head_attempts }}× ·
              {{ formatDurationMs(d.total_elapsed_ms) }}
            </span>
          </div>
          <p class="text-muted-foreground"><ProseText :text="d.stopping_reason" /></p>

          <div v-if="d.violated_expectations?.length" class="space-y-1">
            <p class="text-xs font-medium text-destructive">Violated expectations</p>
            <ul class="space-y-1 text-xs">
              <li
                v-for="(v, vIdx) in d.violated_expectations"
                :key="`${v.observation_id}-${vIdx}`"
                class="rounded bg-muted/50 px-2.5 py-1.5"
              >
                <span class="font-mono">{{ safeText(v.observation_id) }}</span>:
                <ProseText :text="v.description" />
                <span class="text-muted-foreground"> — actual: {{ safeText(v.actual) }}</span>
              </li>
            </ul>
          </div>

          <RunDisclosure
            v-if="d.masked_fields?.length"
            title="Volatile field masking audit"
            :count="d.masked_fields.length"
          >
            <ul class="divide-y px-4 py-2 text-xs">
              <li
                v-for="(m, mIdx) in d.masked_fields"
                :key="`${m.observation_id}-${m.field}-${mIdx}`"
                class="flex flex-wrap items-center gap-2 py-1.5"
              >
                <StatusBadge :value="m.masked ? 'COMPLETED' : 'UNKNOWN'" />
                <span class="font-mono"
                  >{{ safeText(m.observation_id) }}.{{ safeText(m.field) }}</span
                >
                <span class="text-muted-foreground">— {{ safeText(m.reason) }}</span>
              </li>
            </ul>
          </RunDisclosure>
        </article>
      </div>
    </section>

    <section v-if="runtime.comparisons.length" class="space-y-3">
      <h3 class="font-medium">Base vs head runtime observations</h3>
      <div class="divide-y rounded-lg border bg-card">
        <article
          v-for="(c, idx) in runtime.comparisons"
          :key="`comparison-${idx}`"
          class="space-y-3 p-4 text-sm"
        >
          <div class="flex flex-wrap items-center gap-2">
            <StatusBadge :value="c.status" />
            <span class="font-mono text-xs font-medium">
              {{ identityLabel(c.base_identity, c.head_identity) }}
            </span>
            <span
              v-if="c.base_identity || c.head_identity"
              class="ml-auto font-mono text-xs text-muted-foreground"
            >
              <template v-if="c.base_identity">
                base {{ hex(c.base_identity.commit_oid).slice(0, 7) }}
              </template>
              <template v-if="c.base_identity && c.head_identity"> → </template>
              <template v-if="c.head_identity">
                head {{ hex(c.head_identity.commit_oid).slice(0, 7) }}
              </template>
            </span>
          </div>

          <div v-if="c.diffs?.length" class="space-y-2">
            <div
              v-for="(diff, dIdx) in c.diffs"
              :key="`${diff.observation_id}-${dIdx}`"
              class="rounded-md border p-3"
            >
              <div class="mb-2 flex flex-wrap items-center gap-2 text-xs">
                <span class="font-mono font-medium">{{ safeText(diff.observation_id) }}</span>
                <span
                  v-if="diff.exit_code_base !== undefined || diff.exit_code_head !== undefined"
                  class="text-muted-foreground tabular-nums"
                >
                  exit {{ diff.exit_code_base ?? '—' }} → {{ diff.exit_code_head ?? '—' }}
                </span>
              </div>

              <Table v-if="diff.scalar_diffs?.length">
                <TableHeader>
                  <TableRow>
                    <TableHead>Field</TableHead>
                    <TableHead>Change</TableHead>
                    <TableHead>Base</TableHead>
                    <TableHead>Head</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  <TableRow
                    v-for="(sd, sIdx) in diff.scalar_diffs"
                    :key="`${sd.field}-${sIdx}`"
                    class="text-xs"
                  >
                    <TableCell class="font-mono">{{ formatScalarDiff(sd).field }}</TableCell>
                    <TableCell>{{ formatScalarDiff(sd).change }}</TableCell>
                    <TableCell class="max-w-xs font-mono break-all whitespace-normal">
                      {{ formatScalarDiff(sd).base ?? '—' }}
                    </TableCell>
                    <TableCell class="max-w-xs font-mono break-all whitespace-normal">
                      {{ formatScalarDiff(sd).head ?? '—' }}
                    </TableCell>
                  </TableRow>
                </TableBody>
              </Table>

              <p v-if="diff.event_diff" class="mt-2 text-xs text-muted-foreground">
                Events ({{ statusLabel(diff.event_diff.kind) }}): first divergence at index
                {{ diff.event_diff.first_divergent_index }} (base {{ diff.event_diff.base_len }} vs
                head {{ diff.event_diff.head_len }})<template v-if="diff.event_diff.truncated">
                  · truncated</template
                >
              </p>
            </div>
          </div>

          <div v-if="c.gaps?.length" class="space-y-1 text-xs">
            <p class="font-medium text-muted-foreground">Comparison gaps</p>
            <ul class="space-y-1">
              <li v-for="(g, gIdx) in c.gaps" :key="`${g.code}-${gIdx}`">
                <span class="font-mono">{{ g.code }}</span>
                <span v-if="g.observation_id" class="font-mono text-muted-foreground">
                  ({{ safeText(g.observation_id) }})
                </span>
                : <ProseText :text="g.detail" />
              </li>
            </ul>
          </div>

          <p v-if="c.truncation_notes?.length" class="text-xs text-muted-foreground">
            {{ c.truncation_notes.map(safeText).join(' · ') }}
          </p>
        </article>
      </div>
    </section>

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
