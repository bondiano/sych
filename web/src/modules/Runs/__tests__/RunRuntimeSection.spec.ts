import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { ApiError, type Schemas } from '@/modules/Api'

import type { BrowserArtifactPayload } from '../queries'
import {
  formatBytes,
  formatDurationMs,
  formatScalar,
  formatScalarDiff,
  formatTextPreview,
  identityLabel,
  isPreviewableArtifact,
} from '../runtimeFormat'
import RunRuntimeSection from '../ui/RunRuntimeSection.vue'

function sampleIdentity(
  side: 'DIFF_BASE' | 'HEAD',
  commit: string,
): Schemas['ObservationIdentity'] {
  return {
    commit_oid: `git-sha1:${commit}`,
    side,
    scenario_id: 'checkout_confirmation',
    input_digest: 'sha256:' + 'a'.repeat(64),
    profile_name: 'playwright_checkout',
    runner_image_digest: 'ghcr.io/example/pw@sha256:' + 'b'.repeat(64),
    environment_digest: 'sha256:' + 'c'.repeat(64),
  }
}

function sampleRuntime(overrides: Partial<Schemas['RunRuntime']> = {}): Schemas['RunRuntime'] {
  return {
    run_id: 'run-1',
    facts_available: true,
    decisions: [
      {
        schema_version: 1,
        verdict: { status: 'CONFIRMED_REGRESSION' },
        stopping_reason: 'head violated confirmation expectation in 2/2 rounds',
        base_attempts: 2,
        head_attempts: 2,
        total_elapsed_ms: 2450,
        base_identity: sampleIdentity('DIFF_BASE', '1111111111111111111111111111111111111111'),
        head_identity: sampleIdentity('HEAD', '2222222222222222222222222222222222222222'),
        violated_expectations: [
          {
            observation_id: 'checkout',
            description: 'confirmation banner visible',
            actual: 'hidden',
          },
        ],
        masked_fields: [
          {
            observation_id: 'checkout',
            field: 'request_id',
            masked: true,
            reason: 'declared volatile',
          },
        ],
      },
    ],
    comparisons: [
      {
        schema_version: 1,
        status: 'CHANGED',
        base_identity: sampleIdentity('DIFF_BASE', '1111111111111111111111111111111111111111'),
        head_identity: sampleIdentity('HEAD', '2222222222222222222222222222222222222222'),
        diffs: [
          {
            observation_id: 'checkout',
            exit_code_base: 0,
            exit_code_head: 1,
            scalar_diffs: [
              {
                kind: 'changed',
                field: 'banner_visible',
                base: { type: 'bool', value: true },
                head: { type: 'bool', value: false },
              },
              {
                kind: 'added',
                field: 'error_code',
                head: { type: 'text', value: 'E_MISSING' },
              },
              {
                kind: 'removed',
                field: 'order_id',
                base: { type: 'integer', value: 42 },
              },
            ],
            event_diff: {
              kind: 'CONTENT_CHANGED',
              first_divergent_index: 2,
              base_len: 3,
              head_len: 2,
              truncated: false,
            },
          },
        ],
        gaps: [
          {
            code: 'MISSING_HEAD_OBSERVATION',
            observation_id: 'receipt',
            detail: 'receipt observation not emitted on head',
          },
        ],
      },
    ],
    browser_artifacts: [
      {
        artifact_id: 'head_after_login.png',
        content_type: 'image/png',
        size_bytes: 2048,
        sha256: 'sha256:' + 'd'.repeat(64),
        available: true,
      },
      {
        artifact_id: 'console.json',
        content_type: 'application/json',
        size_bytes: 512,
        sha256: 'sha256:' + 'e'.repeat(64),
        available: true,
      },
      {
        artifact_id: 'trace.zip',
        content_type: 'application/zip',
        size_bytes: 4096,
        sha256: 'sha256:' + 'f'.repeat(64),
        available: false,
      },
    ],
    ...overrides,
  }
}

describe('runtimeFormat', () => {
  it('formats scalars, diffs, sizes, durations, and previews', () => {
    expect(formatScalar({ type: 'null' })).toBe('null')
    expect(formatScalar({ type: 'bool', value: true })).toBe('true')
    expect(formatScalar({ type: 'integer', value: 7 })).toBe('7')
    expect(formatScalar({ type: 'decimal', value: '12.50' })).toBe('12.50')
    expect(formatScalar({ type: 'text', value: 'ok' })).toBe('ok')

    expect(
      formatScalarDiff({
        kind: 'changed',
        field: 'status',
        base: { type: 'integer', value: 200 },
        head: { type: 'integer', value: 500 },
      }),
    ).toEqual({ field: 'status', change: 'changed', base: '200', head: '500' })

    expect(identityLabel(undefined, undefined)).toBe('Runtime check')
    expect(formatBytes(512)).toBe('512 B')
    expect(formatBytes(2048)).toBe('2.0 KiB')
    expect(formatBytes(2 * 1024 * 1024)).toBe('2.0 MiB')
    expect(formatDurationMs(450)).toBe('450 ms')
    expect(formatDurationMs(2450)).toBe('2.45 s')
    expect(isPreviewableArtifact('image/png')).toBe('image')
    expect(isPreviewableArtifact('application/json')).toBe('text')
    expect(isPreviewableArtifact('text/plain; charset=utf-8')).toBe('text')
    expect(isPreviewableArtifact('application/zip')).toBeNull()

    expect(formatTextPreview('{"a":1}', 'application/json')).toEqual({
      text: '{\n  "a": 1\n}',
      truncated: false,
    })
    expect(formatTextPreview('abcdefghij', 'text/plain', 5)).toEqual({
      text: 'abcde',
      truncated: true,
    })
  })
})

describe('RunRuntimeSection', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('renders stability decisions, base-vs-head diffs, gaps, and pruned facts notice', () => {
    const wrapper = mount(RunRuntimeSection, {
      props: {
        runId: 'run-1',
        runtime: sampleRuntime({ facts_available: false }),
      },
    })

    const text = wrapper.text()
    expect(text).toContain('pruned by retention')
    expect(text).toContain('confirmed regression')
    expect(text).toContain('playwright_checkout / checkout_confirmation')
    expect(text).toContain('confirmation banner visible')
    expect(text).toContain('banner_visible')
    expect(text).toContain('E_MISSING')
    expect(text).toContain('MISSING_HEAD_OBSERVATION')
    expect(text).toContain('head_after_login.png')
    expect(text).toContain('trace.zip')
  })

  it('previews image and JSON artifacts safely and revokes object URLs on unmount', async () => {
    const createUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:preview-png')
    const revokeUrl = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})
    const loadArtifact = vi.fn<
      (runId: string, artifactId: string) => Promise<BrowserArtifactPayload>
    >((_runId, artifactId) => {
      if (artifactId.endsWith('.png')) {
        return Promise.resolve({
          blob: new Blob(['png-bytes'], { type: 'image/png' }),
          contentType: 'image/png',
        })
      }
      return Promise.resolve({
        blob: new Blob(['{"ok":true}'], { type: 'application/json' }),
        contentType: 'application/json',
      })
    })

    const wrapper = mount(RunRuntimeSection, {
      props: {
        runId: 'run-1',
        runtime: sampleRuntime(),
        loadArtifact,
      },
    })

    const previewButtons = wrapper.findAll('button').filter((b) => b.text() === 'Preview')
    expect(previewButtons).toHaveLength(2)

    await previewButtons[0]!.trigger('click')
    await flushPromises()
    expect(loadArtifact).toHaveBeenCalledWith('run-1', 'head_after_login.png')
    expect(createUrl).toHaveBeenCalledTimes(1)
    expect(wrapper.find('img').attributes('src')).toBe('blob:preview-png')

    // Switching to JSON preview revokes the previous PNG object URL and renders escaped text.
    await previewButtons[1]!.trigger('click')
    await flushPromises()
    expect(revokeUrl).toHaveBeenCalledWith('blob:preview-png')
    expect(wrapper.find('pre').text()).toContain('"ok": true')

    // Switch back to image and unmount to verify cleanup on unmount.
    await previewButtons[0]!.trigger('click')
    await flushPromises()
    wrapper.unmount()
    expect(revokeUrl).toHaveBeenCalledTimes(2)
  })

  it('surfaces errors when loading a browser artifact fails', async () => {
    const loadArtifact = vi.fn<
      (runId: string, artifactId: string) => Promise<BrowserArtifactPayload>
    >(() => Promise.reject(new ApiError(409, 'RESULT_PRUNED', 'artifact was removed by retention')))

    const wrapper = mount(RunRuntimeSection, {
      props: {
        runId: 'run-1',
        runtime: sampleRuntime(),
        loadArtifact,
      },
    })

    const previewBtn = wrapper.findAll('button').find((b) => b.text() === 'Preview')
    await previewBtn!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('artifact was removed by retention')
  })
})
