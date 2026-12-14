import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/modules/Api'

import ReportApp from '../ReportApp.vue'

function sampleView(lang: Schemas['ReviewLanguage'] = 'en'): Schemas['ReportView'] {
  const sha = 'sha1:' + '1'.repeat(40)
  const snapId = 'sha256:' + '2'.repeat(64)
  const digest = 'sha256:' + '3'.repeat(64)
  return {
    schema_version: 1,
    header: {
      run_id: '0192f000-0000-7000-8000-000000000010',
      result_id: '0192f000-0000-7000-8000-000000000011',
      review_revision: 2,
      snapshot: {
        schema_version: 1,
        id: snapId,
        repository: 'local:demo',
        target_ref: 'main',
        target_tip: sha,
        diff_base: sha,
        head: sha,
        head_ref: 'feat/demo',
        head_kind: 'STAGED',
        comparison: 'MERGE_BASE',
        source_manifest_hash: digest,
        diff_manifest_hash: digest,
        created_at: '2026-11-28T00:00:00Z',
      },
      recommendation: 'ATTENTION_REQUIRED',
      coverage: 'PARTIAL',
      execution_outcome: 'PLAN_EXECUTED',
      counts: [
        { severity: 'HIGH', category: 'DEFECT', count: 1 },
        { severity: 'LOW', category: 'NIT', count: 1 },
      ],
      usage: {
        model_attempts: 2,
        input_tokens: 1200,
        output_tokens: 300,
        reasoning_tokens: 0,
        unknown_usage_attempts: 0,
        cost: { known: 4500, reference_estimate: 4500, unknown_cost_attempts: 0 },
        routes: [],
      },
      language: lang,
      created_at: '2026-11-28T00:00:00Z',
      provenance: { engine_version: '0.2.0', model_adapters: ['fake'] },
      scope: {
        revision: 1,
        units: [
          {
            id: '0192f000-0000-7000-8000-000000000012',
            title: 'orders',
            paths: ['src/orders.rs'],
          },
        ],
        required_obligation_ids: [],
        requested_profiles: ['correctness'],
        excluded: [],
      },
    },
    findings: [
      {
        id: '0192f000-0000-7000-8000-000000000013',
        category: 'DEFECT',
        severity: 'HIGH',
        lifecycle: 'OPEN',
        verification_status: 'CONFIRMED',
        support: 'STATIC_TRACE',
        title: 'Unchecked order total',
        explanation: 'Overflow wraps silently.',
        picture: 'orders ──> billing',
        triggering_conditions: ['when quantity is large'],
        consequence: 'undercharged order',
        anchors: [
          {
            reference: {
              snapshot_id: snapId,
              side: 'HEAD',
              path: 'src/orders.rs',
              blob_oid: sha,
              start_line: 2,
              end_line: 2,
              content_sha256: digest,
            },
            excerpt: {
              first_line: 1,
              text: 'pub fn total(q: u32, p: u32) -> u32 {\n    q * p\n}\n',
            },
            diff: '--- a/src/orders.rs\n+++ b/src/orders.rs\n@@ -1,3 +1,3 @@\n pub fn total(q: u32, p: u32) -> u32 {\n-    q.saturating_mul(p)\n+    q * p\n }\n',
          },
        ],
        also: [],
        suggested_action: 'Use checked_mul.',
        validation_expectation: 'Overflow returns an error.',
        limitations: [],
        rule_id: null,
        remediation: null,
        suggested_patch:
          'diff --git a/src/orders.rs b/src/orders.rs\n--- a/src/orders.rs\n+++ b/src/orders.rs\n@@ -1,3 +1,3 @@\n pub fn total(q: u32, p: u32) -> u32 {\n-    q * p\n+    q.saturating_mul(p)\n }\n',
        fix_note: null,
      },
      {
        id: '0192f000-0000-7000-8000-000000000014',
        category: 'NIT',
        severity: 'LOW',
        lifecycle: 'OPEN',
        verification_status: 'CONFIRMED',
        support: 'PREFERENCE',
        title: 'Short parameter name',
        explanation: 'Prefer `price`.',
        triggering_conditions: [],
        consequence: '',
        anchors: [
          {
            reference: {
              snapshot_id: snapId,
              side: 'HEAD',
              path: 'src/other.rs',
              blob_oid: sha,
              start_line: 1,
              end_line: 1,
              content_sha256: digest,
            },
            excerpt: null,
            diff: null,
          },
        ],
        also: [],
        suggested_action: 'Rename `p` to `price`.',
        validation_expectation: '',
        limitations: [],
        rule_id: null,
        remediation: null,
        suggested_patch: null,
        fix_note: null,
      },
    ],
    gaps: {
      unknown_obligations: [
        {
          id: '0192f000-0000-7000-8000-000000000015',
          rule_id: 'EFFECT-01',
          question: 'Event committed with order',
          required: true,
          reason_code: 'NOT_ASSESSED',
          next_evidence_needed: 'model pass',
        },
      ],
      paths: [],
      open_questions: [],
      unresolved_candidates: [],
    },
    fixes_patch:
      'diff --git a/src/orders.rs b/src/orders.rs\n--- a/src/orders.rs\n+++ b/src/orders.rs\n@@ -1,3 +1,3 @@\n pub fn total(q: u32, p: u32) -> u32 {\n-    q * p\n+    q.saturating_mul(p)\n }\n',
    obligations: [
      {
        id: '0192f000-0000-7000-8000-000000000015',
        rule_id: 'EFFECT-01',
        rule_version: 1,
        question: 'Event committed with order',
        required: true,
        risk_level: 'HIGH',
        review_unit_ids: [],
        code_refs: [],
        applicability: 'APPLIES',
        acceptance_criterion: 'Committed together',
        acceptable_evidence_kinds: ['source'],
        status: 'UNKNOWN',
        reason_code: 'NOT_ASSESSED',
        next_evidence_needed: 'model pass',
        evidence_ids: [],
        limitations: [],
      },
    ],
  }
}

describe('ReportApp', () => {
  it('renders verdict, fix-first list, grouped files, gaps, architecture and collapsed sections', async () => {
    const wrapper = mount(ReportApp, { props: { view: sampleView('en') } })
    expect(wrapper.text()).toContain('1 problem, 1 high or critical')
    expect(wrapper.text()).toContain('staged index (uncommitted)')
    expect(wrapper.text()).toContain('Fix first')
    expect(wrapper.text()).toContain('src/orders.rs')
    expect(wrapper.text()).toContain('src/other.rs')
    expect(wrapper.text()).toContain('Coverage gaps and unknowns')
    expect(wrapper.text()).toContain('EFFECT-01')
    expect(wrapper.text()).toContain('orders ──> billing')
    expect(wrapper.text()).toContain('Copy patch')

    // Filter by file path
    const input = wrapper.find('input[type="search"]')
    await input.setValue('orders')
    const findingsSection = wrapper.get('[data-section="findings"]').text()
    expect(findingsSection).toContain('Unchecked order total')
    expect(findingsSection).not.toContain('Short parameter name')
  })

  it('keeps the verdict and coverage gap visible when no files match', async () => {
    const wrapper = mount(ReportApp, { props: { view: sampleView() } })
    await wrapper.get('input[type="search"]').setValue('missing-file')
    expect(wrapper.get('[data-section="findings"]').text()).toContain('No findings match')
    expect(wrapper.get('#coverage-gaps').text()).toContain('EFFECT-01')
    expect(wrapper.get('main').text()).toContain('1 problem, 1 high or critical')
  })

  it('follows Russian labels when review.language is ru', () => {
    const wrapper = mount(ReportApp, { props: { view: sampleView('ru') } })
    expect(wrapper.text()).toContain('Отчёт о ревью')
    expect(wrapper.text()).toContain('Исправить в первую очередь')
    expect(wrapper.text()).toContain('Что не проверено')
    expect(wrapper.text()).toContain('Копировать патч')
  })

  it('displays closed and merged pull request states and links excerpts to GitHub blobs', () => {
    const view = sampleView('en')
    view.header.target = {
      provider: 'github',
      base_url: 'https://ghe.corp.example',
      repository: 'acme/shop',
      url: 'https://ghe.corp.example/acme/shop/pull/42',
      pull_request: 42,
      pull_request_status: 'CLOSED',
      fork: true,
    }
    view.header.code_links = {
      provider: 'github',
      base_url: 'https://ghe.corp.example',
      repo: 'acme/shop',
      head: '1'.repeat(40),
      base: '1'.repeat(40),
    }

    const closedWrapper = mount(ReportApp, { props: { view } })
    expect(closedWrapper.text()).toContain('closed pull request')
    expect(closedWrapper.text()).toContain('fork head')
    expect(closedWrapper.text()).toContain('acme/shop#42')
    const blobHref = `https://ghe.corp.example/acme/shop/blob/${'1'.repeat(40)}/src/orders.rs#L2`
    expect(closedWrapper.find(`a[href="${blobHref}"]`).exists()).toBe(true)

    view.header.target.pull_request_status = 'MERGED'
    const mergedWrapper = mount(ReportApp, { props: { view } })
    expect(mergedWrapper.text()).toContain('merged pull request')
  })

  it('names a GitLab merge request group/project!N and links excerpts to GitLab blobs', () => {
    const view = sampleView('en')
    view.header.target = {
      provider: 'gitlab',
      base_url: 'https://gitlab.com',
      repository: 'acme/platform/shop',
      url: 'https://gitlab.com/acme/platform/shop/-/merge_requests/7',
      pull_request: 7,
      pull_request_status: 'OPEN',
    }
    view.header.code_links = {
      provider: 'gitlab',
      base_url: 'https://gitlab.com',
      repo: 'acme/platform/shop',
      head: '1'.repeat(40),
      base: '1'.repeat(40),
    }

    const wrapper = mount(ReportApp, { props: { view } })
    expect(wrapper.text()).toContain('acme/platform/shop!7')
    expect(wrapper.text()).toContain('open merge request')
    expect(wrapper.text()).not.toContain('pull request')
    const blobHref = `https://gitlab.com/acme/platform/shop/-/blob/${'1'.repeat(40)}/src/orders.rs#L2`
    expect(wrapper.find(`a[href="${blobHref}"]`).exists()).toBe(true)
  })

  it('shows model answers reused from an earlier run and the money not spent again', () => {
    const plain = mount(ReportApp, { props: { view: sampleView('en') } })
    expect(plain.get('[data-section="lead"]').text()).not.toContain('reused from an earlier run')
    const view = sampleView('en')
    view.header.usage.reused_calls = 3
    view.header.usage.saved = 12_000
    const lead = mount(ReportApp, { props: { view } }).get('[data-section="lead"]').text()
    expect(lead).toContain('+3 reused from an earlier run')
    expect(lead).toContain('not spent again')
  })

  it('displays review depth mode, reason and skipped checks in English and Russian', () => {
    const enView = sampleView('en')
    enView.header.routing = {
      selected_mode: 'standard',
      requested_mode: 'deep_verification',
      reason: 'branch rule `main` defaults to deep_verification; verification unavailable',
      target_branch: 'main',
      head_branch: 'feat/auth',
      matched_branch_rule: 'main',
      matched_change_classes: ['auth'],
      escalated: false,
      budget_exhausted: false,
      verification_fallback: true,
      skipped_checks: [
        {
          check: 'execution_profiles',
          reason: 'execution is disabled on this server',
          degraded: true,
        },
      ],
    }
    const enLead = mount(ReportApp, { props: { view: enView } })
      .get('[data-section="lead"]')
      .text()
    expect(enLead).toContain('Standard (standard)')
    expect(enLead).toContain('requested: deep_verification')
    expect(enLead).toContain('execution_profiles (execution is disabled on this server)')

    const ruView = sampleView('ru')
    ruView.header.routing = enView.header.routing
    const ruLead = mount(ReportApp, { props: { view: ruView } })
      .get('[data-section="lead"]')
      .text()
    expect(ruLead).toContain('Стандартный (standard)')
    expect(ruLead).toContain('запрошен: deep_verification')
    expect(ruLead).toContain('Пропущенные проверки')
  })

  it('shows first-run notice and compared project history counts, lists and badges', () => {
    const first = sampleView('en')
    first.project_history = {
      counts: { new: 0, remaining: 0, fixed: 0, not_comparable: 0 },
      new: [],
      remaining: [],
      fixed: [],
      not_comparable: [],
    }
    const firstHistory = mount(ReportApp, { props: { view: first } })
      .get('[data-section="history"]')
      .text()
    expect(firstHistory).toContain('First project review')

    const compared = sampleView('en')
    compared.findings[0]!.history_status = 'NEW'
    compared.findings[1]!.history_status = 'REMAINING'
    compared.project_history = {
      compared_run_id: '0192f000-0000-7000-8000-000000000009',
      compared_head: 'sha1:' + 'a'.repeat(40),
      counts: { new: 1, remaining: 1, fixed: 1, not_comparable: 1 },
      new: [
        {
          finding_id: compared.findings[0]!.id,
          fingerprint: 'sha256:' + '4'.repeat(64),
          category: 'DEFECT',
          severity: 'HIGH',
          title: 'Unchecked order total',
          path: 'src/orders.rs',
          line: 2,
        },
      ],
      remaining: [
        {
          finding_id: compared.findings[1]!.id,
          fingerprint: 'sha256:' + '5'.repeat(64),
          category: 'NIT',
          severity: 'LOW',
          title: 'Short parameter name',
          path: 'src/orders.rs',
          line: 1,
        },
      ],
      fixed: [
        {
          finding_id: '0192f000-0000-7000-8000-000000000099',
          fingerprint: 'sha256:' + '6'.repeat(64),
          category: 'DEFECT',
          severity: 'HIGH',
          title: 'Old secret removed',
          path: 'src/secret.txt',
          line: 1,
        },
      ],
      not_comparable: [
        {
          finding_id: '0192f000-0000-7000-8000-000000000098',
          fingerprint: 'sha256:' + '7'.repeat(64),
          category: 'DEFECT',
          severity: 'HIGH',
          title: 'Excluded generated file',
          path: 'src/gen.rs',
          line: 1,
          reason: 'src/gen.rs was excluded or unreviewed in current run (GENERATED)',
        },
      ],
    }
    const wrapper = mount(ReportApp, { props: { view: compared } })
    const history = wrapper.get('[data-section="history"]').text()
    expect(history).toContain('0192f000-0000-7000-8000-000000000009')
    expect(history).toContain('Old secret removed')
    expect(history).toContain('Excluded generated file')
    expect(history).toContain('GENERATED')
    expect(wrapper.get(`[id="finding-${compared.findings[0]!.id}"]`).text()).toContain('new')
    expect(wrapper.get(`[id="finding-${compared.findings[1]!.id}"]`).text()).toContain('remaining')
  })

  it('renders project selection reasons and advisory synthesis themes', () => {
    const view = sampleView('en')
    view.project_review = {
      window_days: 90,
      max_units: 12,
      continued_from: '0192f000-0000-7000-8000-000000000008',
      selected: [
        {
          path: 'src/orders.rs',
          blob_oid: 'sha1:' + '1'.repeat(40),
          rank: 1,
          bucket: 'src',
          score: 215,
          breadth_pick: true,
          signals: {
            commits: 6,
            fix_commits: 2,
            lines: 180,
            static_findings: 1,
            fan_in: 4,
            tested: false,
          },
          reason: 'top risk in src (score 215): 6 commits (2 fix), 1 static findings, fan-in 4',
        },
      ],
      carried_forward: [
        {
          path: 'src/lib.rs',
          blob_oid: 'sha1:' + '2'.repeat(40),
          from_run_id: '0192f000-0000-7000-8000-000000000008',
        },
      ],
      synthesis: {
        advisory: true,
        summary: 'Address arithmetic overflow in order totals before minor naming cleanup.',
        themes: [
          {
            title: 'Integer overflow in billing math',
            priority: 1,
            finding_ids: [view.findings[0]!.id],
            recommendation: 'Use checked_mul to prevent silent wraparound.',
          },
        ],
      },
    }
    const wrapper = mount(ReportApp, { props: { view } })
    const syn = wrapper.get('[data-section="synthesis"]').text()
    expect(syn).toContain('advisory synthesis')
    expect(syn).toContain('Integer overflow in billing math')
    expect(syn).toContain('Unchecked order total')
    const sel = wrapper.get('[data-section="selection"]').text()
    expect(sel).toContain('src/orders.rs')
    expect(sel).toContain('top risk in src')
    expect(sel).toContain('1 carried forward')
  })
})
