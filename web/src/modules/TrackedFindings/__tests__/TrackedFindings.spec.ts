import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query'
import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { Schemas } from '@/modules/Api'

const sent: { url: string; key: string | null; body: unknown }[] = []

vi.stubGlobal(
  'fetch',
  vi.fn(async (request: Request) => {
    sent.push({
      url: request.url,
      key: request.headers.get('idempotency-key'),
      body: request.method === 'POST' ? await request.json() : null,
    })
    return new Response(JSON.stringify(sampleSummary({ state: 'ACCEPTED_RISK' })), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  }),
)

const { default: AcceptRiskForm } = await import('../ui/AcceptRiskForm.vue')
const { default: TrackedFindingDetail } = await import('../ui/TrackedFindingDetail.vue')
const { default: TrackedFindingsTable } = await import('../ui/TrackedFindingsTable.vue')

function sampleSummary(
  overrides: Partial<Schemas['TrackedFindingSummary']> = {},
): Schemas['TrackedFindingSummary'] {
  return {
    id: 42,
    repository: { id: 1, connection_id: 'gh', full_name: 'acme/orders' },
    target_branch: 'main',
    fingerprint: 'sha256:abc',
    state: 'OPEN',
    category: 'RULE_VIOLATION',
    severity: 'HIGH',
    title: 'Missing idempotency guard',
    rule_id: 'ORDER-01',
    rule_version: 2,
    path: 'src/orders.rs',
    start_line: 14,
    end_line: 22,
    first_change_id: 10,
    first_change_number: 101,
    first_run_id: '01950000-0000-7000-8000-000000000001',
    first_finding_id: '01950000-0000-7000-8000-000000000002',
    first_finding_row_id: 5,
    first_head_sha: '1111111111111111111111111111111111111111',
    first_merge_commit_sha: '2222222222222222222222222222222222222222',
    first_evidence_ids: ['ev-1'],
    first_seen_at: 1_800_000_000,
    age_seconds: 172_800,
    last_checked_at: 1_800_172_800,
    last_checked_run_id: '01950000-0000-7000-8000-000000000003',
    last_checked_change_id: 12,
    last_checked_change_number: 104,
    last_check_outcome: 'PROPOSED_FIX',
    last_check_reason: 'ORDER-01 assessed SUPPORTED on open PR',
    proposed_fix_change_id: 12,
    proposed_fix_change_number: 104,
    proposed_fix_run_id: '01950000-0000-7000-8000-000000000003',
    proposed_fix_basis: 'ORDER-01 assessed SUPPORTED on open PR',
    proposed_fix_at: 1_800_172_800,
    resolved_change_id: null,
    resolved_change_number: null,
    resolved_run_id: null,
    resolved_head_sha: null,
    resolved_merge_commit_sha: null,
    resolved_basis: null,
    resolved_evidence_ids: [],
    resolved_at: null,
    accepted_by: null,
    accepted_reason: null,
    accepted_at: null,
    updated_at: 1_800_172_800,
    ...overrides,
  }
}

const RouterLinkStub = {
  props: ['to'],
  template: '<a :href="to"><slot /></a>',
}

afterEach(() => {
  sent.length = 0
})

describe('TrackedFindings UI', () => {
  it('agrees with API counts and displays severity, path, age, original PR, last check, proposed fix, and resolving PR', () => {
    const counts: Schemas['TrackedFindingCounts'] = {
      total: 4,
      open: 1,
      with_proposed_fix: 1,
      resolved: 1,
      obsolete: 1,
      accepted_risk: 1,
    }
    const items = [
      sampleSummary(),
      sampleSummary({
        id: 43,
        state: 'RESOLVED',
        title: 'Closed defect',
        path: 'src/pay.rs',
        first_change_id: 11,
        first_change_number: 102,
        proposed_fix_change_id: null,
        proposed_fix_change_number: null,
        resolved_change_id: 15,
        resolved_change_number: 109,
        resolved_at: 1_800_200_000,
        last_check_outcome: 'RESOLVED',
        last_check_reason: 'verified fix on main',
      }),
    ]
    const wrapper = mount(TrackedFindingsTable, {
      props: { items, counts },
      global: { stubs: { RouterLink: RouterLinkStub } },
    })
    const text = wrapper.text()
    expect(text).toContain('Total')
    expect(text).toContain('4')
    expect(text).toContain('Missing idempotency guard')
    expect(text).toContain('acme/orders@main')
    expect(text).toContain('ORDER-01 v2')
    expect(text).toContain('src/orders.rs:14')
    expect(text).toContain('2 d')
    expect(text).toContain('#101')
    expect(text).toContain('Proposed PR #104')
    expect(text).toContain('PR #109')
    expect(text).toContain('ORDER-01 assessed SUPPORTED on open PR')
  })

  it('renders append-only observation history and original finding details', () => {
    const detail: Schemas['TrackedFindingDetail'] = {
      summary: sampleSummary({
        state: 'RESOLVED',
        resolved_change_id: 15,
        resolved_change_number: 109,
        resolved_at: 1_800_200_000,
        resolved_basis: 'ORDER-01 assessed SUPPORTED on merged PR',
      }),
      observations: [
        {
          id: 1,
          kind: 'MERGED_OPEN',
          source_kind: 'MERGED_PR',
          change_id: 10,
          change_number: 101,
          run_id: '01950000-0000-7000-8000-000000000001',
          finding_id: '01950000-0000-7000-8000-000000000002',
          finding_row_id: 5,
          head_sha: '1111',
          merge_commit_sha: '2222',
          rule_version: 2,
          outcome: 'CONFIRMED',
          reason: 'merged with open defect',
          actor: null,
          evidence_ids: ['ev-1'],
          at: 1_800_000_000,
        },
        {
          id: 2,
          kind: 'CHECKED_OPEN',
          source_kind: 'MERGED_PR',
          change_id: 11,
          change_number: 103,
          run_id: '01950000-0000-7000-8000-000000000004',
          finding_id: null,
          finding_row_id: null,
          head_sha: '3333',
          merge_commit_sha: '4444',
          rule_version: 2,
          outcome: 'PARTIAL_REVIEW',
          reason: 'the new revision was reviewed partially',
          actor: null,
          evidence_ids: [],
          at: 1_800_050_000,
        },
        {
          id: 3,
          kind: 'RESOLVED',
          source_kind: 'MERGED_PR',
          change_id: 15,
          change_number: 109,
          run_id: '01950000-0000-7000-8000-000000000005',
          finding_id: null,
          finding_row_id: null,
          head_sha: '5555',
          merge_commit_sha: '6666',
          rule_version: 2,
          outcome: 'RESOLVED',
          reason: 'ORDER-01 assessed SUPPORTED on merged PR',
          actor: null,
          evidence_ids: ['ev-2'],
          at: 1_800_200_000,
        },
      ],
      original_finding: null,
    }
    const wrapper = mount(TrackedFindingDetail, {
      props: { detail },
      global: { stubs: { RouterLink: RouterLinkStub } },
    })
    const text = wrapper.text()
    expect(text).toContain('Observation history (3)')
    expect(text).toContain('merged with open defect')
    expect(text).toContain('the new revision was reviewed partially')
    expect(text).toContain('ORDER-01 assessed SUPPORTED on merged PR')
    expect(text).toContain('PR #109')
  })

  it('submits explicit risk acceptance with an idempotency key', async () => {
    const wrapper = mount(AcceptRiskForm, {
      props: { trackedFindingId: 42 },
      global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
    })
    await wrapper.find('textarea').setValue(' legacy path retiring next quarter ')
    await wrapper.find('form').trigger('submit')
    await flushPromises()
    expect(sent).toHaveLength(1)
    expect(sent[0]?.url).toContain('/v1/tracked-findings/42/accept-risk')
    expect(sent[0]?.body).toEqual({ reason: 'legacy path retiring next quarter' })
    expect(sent[0]?.key).toMatch(/^[0-9a-f-]{36}$/)
  })
})
