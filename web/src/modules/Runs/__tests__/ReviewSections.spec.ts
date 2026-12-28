import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'

import type { Schemas } from '@/modules/Api'

import DeployContextSection from '../ui/DeployContextSection.vue'
import FindingProvenanceBlocks from '../ui/FindingProvenanceBlocks.vue'
import KeptCheckResultsSection from '../ui/KeptCheckResultsSection.vue'
import RequirementsSection from '../ui/RequirementsSection.vue'
import RevisionContinuityBanner from '../ui/RevisionContinuityBanner.vue'

function refCode(
  side: 'DIFF_BASE' | 'HEAD',
  path: string,
  startLine: number,
  endLine: number,
): Schemas['CodeRef'] {
  return {
    snapshot_id: '01950000-0000-7000-8000-000000000099',
    side,
    path,
    blob_oid: 'git-sha1:' + '9'.repeat(40),
    start_line: startLine,
    end_line: endLine,
    content_sha256: 'sha256:' + '8'.repeat(64),
  }
}

describe('Review sections', () => {
  it('renders RequirementsSection with head-blind runtime check outcomes and gaps', () => {
    const report: Schemas['RequirementsReport'] = {
      schema_version: 1,
      document_sha256: 'sha256:' + 'a'.repeat(64),
      source_label: 'requirements.md',
      criteria_count: 2,
      truncated: true,
      truncation_note: 'Truncated after 20 criteria.',
      rows: [
        {
          criterion_id: 'REQ-1',
          source_lines: { start: 3, end: 5 },
          text: 'Return 409 when the checkout token is reused.',
          status: 'MET',
          rationale: 'Handler rejects duplicate idempotency keys.',
          anchors: [refCode('HEAD', 'src/checkout.rs', 12, 20)],
          runtime_check: {
            verdict: 'INTENDED_CHANGE_MATCHED',
            detail: 'Second POST returned 409 on stable HEAD.',
            field_outcomes: [
              {
                expectation_id: 'exp-1',
                observation_id: 'checkout',
                field_label: 'http.status',
                role: 'task_requirement',
                head_passed: true,
                verdict: 'INTENDED_CHANGE_MATCHED',
                detail: 'observed 409',
              },
            ],
          },
        },
        {
          criterion_id: 'REQ-2',
          source_lines: { start: 6, end: 8 },
          text: 'Audit log records actor identity.',
          status: 'CHECK_MANUALLY',
          rationale: 'No audit sink in diff.',
          manual_reason: 'Requires staging audit table check.',
          remaining_question: 'Is actor propagated from middleware?',
        },
      ],
      gaps: ['External billing service not executed.'],
      dropped_citations: ['Removed stale anchor src/old.rs:1'],
    }

    const wrapper = mount(RequirementsSection, { props: { report } })
    const text = wrapper.text()
    expect(text).toContain('requirements.md')
    expect(text).toContain('REQ-1')
    expect(text).toContain('INTENDED_CHANGE_MATCHED'.toLowerCase().replace(/_/g, ' '))
    expect(text).toContain('http.status')
    expect(text).toContain('Requires staging audit table check.')
    expect(text).toContain('External billing service not executed.')

    const ru = mount(RequirementsSection, { props: { report, language: 'ru' } })
    expect(ru.text()).toContain('Runtime-ожидания')
  })

  it('renders RevisionContinuityBanner only when counts are non-zero', () => {
    const empty = mount(RevisionContinuityBanner, {
      props: {
        continuity: {
          advice_revisions: 0,
          confirmed_advice_regressions: 0,
          new_occurrences_elsewhere: 0,
          unlinked_prior_claims: 0,
        },
      },
    })
    expect(empty.text().trim()).toBe('')

    const populated = mount(RevisionContinuityBanner, {
      props: {
        continuity: {
          advice_revisions: 1,
          confirmed_advice_regressions: 2,
          new_occurrences_elsewhere: 1,
          unlinked_prior_claims: 1,
        },
      },
    })
    expect(populated.text()).toContain('1 revised earlier advice')
    expect(populated.text()).toContain('2 confirmed regressions from earlier advice')
  })

  it('renders FindingProvenanceBlocks with revision link, business invariant, and kept check', () => {
    const wrapper = mount(FindingProvenanceBlocks, {
      props: {
        revisionLink: {
          relation: 'ADVICE_REGRESSION',
          prior_review_revision: 1,
          prior_comment_url: 'https://github.com/o/r/pull/1#discussion_r1',
          prior_suggested_action: 'Remove lock around cache update.',
          reason: 'Removing the lock introduced a lost update on HEAD.',
        },
        invariant: {
          domain: 'idempotency',
          invariant_statement: 'Duplicate webhook deliveries execute once.',
          invariant_sources: [refCode('DIFF_BASE', 'src/hook.rs', 10, 18)],
          affected_changes: [refCode('HEAD', 'src/hook.rs', 10, 25)],
          observable_mismatch: 'Second delivery inserts duplicate row.',
          verification_kind: 'EXECUTED_REGRESSION',
          focused_test: {
            name: 'webhook_dedup_regression',
            domain: 'idempotency',
            invariant_statement: 'Duplicate webhook deliveries execute once.',
            setup: 'Seed one delivery',
            action: 'Replay identical delivery',
            expected_events: ['deduplicated'],
            target_tests: [],
          },
        },
        keptCheck: {
          check_id: '01950000-0000-7000-8000-000000000001',
          source_change_number: 42,
          source_finding_id: '01950000-0000-7000-8000-000000000002',
          source_head_oid: 'git-sha1:' + '1'.repeat(40),
          source_run_id: '01950000-0000-7000-8000-000000000003',
          source_result_id: '01950000-0000-7000-8000-000000000004',
        },
      },
    })

    const text = wrapper.text()
    expect(text).toContain('Prior revision #1')
    expect(text).toContain('Removing the lock introduced a lost update on HEAD.')
    expect(wrapper.find('a').attributes('href')).toBe('https://github.com/o/r/pull/1#discussion_r1')
    expect(text).toContain('idempotency')
    expect(text).toContain('Duplicate webhook deliveries execute once.')
    expect(text).toContain('webhook_dedup_regression')
    expect(text).toContain('PR #42')
  })

  it('renders KeptCheckResultsSection and DeployContextSection', () => {
    const kept = mount(KeptCheckResultsSection, {
      props: {
        results: [
          {
            check_id: '01950000-0000-7000-8000-000000000001',
            title: 'Checkout confirmation banner stays visible',
            status: { status: 'REINTRODUCED_REGRESSION' },
            source_change_number: 18,
            source_finding_id: '01950000-0000-7000-8000-000000000002',
            source_head_oid: 'git-sha1:' + '2'.repeat(40),
            source_run_id: '01950000-0000-7000-8000-000000000003',
            detail: 'Banner missing on HEAD in 2/2 rounds.',
          },
        ],
      },
    })
    expect(kept.text()).toContain('Checkout confirmation banner stays visible')
    expect(kept.text()).toContain('reintroduced regression')
    expect(kept.text()).toContain('PR #18')

    const deploy = mount(DeployContextSection, {
      props: {
        context: {
          schema_version: 1,
          source_snapshot_id: '01950000-0000-7000-8000-000000000009',
          head_oid: 'git-sha1:' + 'a'.repeat(40),
          diff_base_oid: 'git-sha1:' + 'b'.repeat(40),
          target_tip_oid: 'git-sha1:' + 'c'.repeat(40),
          services: [
            {
              name: 'billing-api',
              mapping_source: 'explicit_policy',
              matched_changed_paths: ['services/billing/src/main.rs'],
              manifests: [],
              permissions: [],
              observability: [],
              missing_context: ['Helm values template unrendered'],
            },
          ],
          alert_references: [
            {
              path: 'ops/alerts.yaml',
              source_path: 'services/billing/src/main.rs',
              format: 'prometheus',
              alert_name: 'HighCheckoutErrors',
              metric_name: 'checkout_errors_total',
              renamed_to: 'checkout_failures_total',
              updated_in_change: false,
              revision_oid: 'git-sha1:' + 'a'.repeat(40),
              code_ref: refCode('HEAD', 'ops/alerts.yaml', 12, 16),
            },
          ],
          analyzers: [
            {
              tool: 'kubeconform',
              status: 'READY',
              files: ['k8s/deploy.yaml'],
              validated_resources: 2,
              diagnostics_count: 0,
              limitations: [],
            },
          ],
          imported_infra: ['terraform_plan: 1 update'],
          unmapped_packages: ['tools/helper'],
          limitations: ['Observability repo outside workspace'],
        },
      },
    })
    const dText = deploy.text()
    expect(dText).toContain('billing-api')
    expect(dText).toContain('checkout_errors_total')
    expect(dText).toContain('checkout_failures_total')
    expect(dText).toContain('kubeconform')
    expect(dText).toContain('terraform_plan: 1 update')
  })
})
