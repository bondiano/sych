import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query'
import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'

import type { Schemas } from '@/modules/Api'

interface RecordedRequest {
  method: string
  url: string
  key: string | null
  body: unknown
}

const sent: RecordedRequest[] = []
let handler: (request: Request, recorded: RecordedRequest) => Response = () =>
  jsonResponse({ items: [] })

function jsonResponse(payload: unknown, status = 200) {
  return new Response(JSON.stringify(payload), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

vi.stubGlobal(
  'fetch',
  vi.fn(async (request: Request) => {
    const recorded: RecordedRequest = {
      method: request.method,
      url: request.url,
      key: request.headers.get('idempotency-key'),
      body: request.method === 'POST' ? await request.json() : null,
    }
    sent.push(recorded)
    return handler(request, recorded)
  }),
)

// The API client captures `fetch` when imported, so runtime imports come after the stub.
const { can } = await import('@/modules/Session')
const { parseKeptCheckState } = await import('../queries')
const { default: KeptChecksView } = await import('../ui/KeptChecksView.vue')

const RouterLinkStub = {
  props: ['to'],
  template: '<a :href="to"><slot /></a>',
}

function sampleCheck(overrides: Partial<Schemas['KeptCheck']> = {}): Schemas['KeptCheck'] {
  return {
    schema_version: 1,
    check_id: '01950000-0000-7000-8000-000000000010',
    repository_id: 7,
    access_scope: 'repo:acme/orders',
    dedup_key: 'sha256:dedup-1',
    state: 'ACTIVE',
    title: 'Prevent duplicate order charge on retry',
    profile_name: 'rust-tests',
    profile_image_digest: 'sha256:1234567890abcdef',
    scenario: {
      schema_version: 1,
      focused_test: {
        name: 'idempotent_charge_retry',
        domain: 'idempotency',
        invariant_statement: 'Retrying a charge with the same key must charge once',
        setup: 'Seed one pending order in the test ledger',
        action: 'POST /charge twice with identical idempotency key',
        expected_events: ['charge.created'],
        target_tests: ['orders::tests::idempotent_charge_retry'],
      },
      expectations: [
        {
          kind: 'event_count_equals',
          observation_id: 'obs-1',
          event_name: 'charge.created',
          expected_count: 1,
        },
      ],
      policy: {
        schema_version: 1,
        initial_base_rounds: 2,
        initial_head_rounds: 1,
        confirm_head_rounds: 2,
        max_rounds_per_side: 4,
        max_total_elapsed_ms: 120_000,
      },
      seed: 'seed-42',
    },
    scope_paths: ['crates/orders/**', 'crates/billing/src/charge.rs'],
    source_change_id: 19,
    source_change_number: 412,
    source_head_oid: 'abcdef1234567890abcdef1234567890abcdef12',
    source_base_oid: '0000000000000000000000000000000000000001',
    source_run_id: '01950000-0000-7000-8000-000000000001',
    source_result_id: '01950000-0000-7000-8000-000000000002',
    source_finding_id: '01950000-0000-7000-8000-000000000003',
    source_fingerprint: 'sha256:fp-1',
    created_by: 'alice',
    created_at: '2026-04-01T12:00:00Z',
    retired_by: null,
    retired_reason: null,
    retired_at: null,
    ...overrides,
  }
}

function mountView(
  props: {
    repositoryId?: number
    state?: Schemas['KeptCheckState']
    canMaintain?: boolean
    queryClient?: QueryClient
  } = {},
) {
  const queryClient =
    props.queryClient ??
    new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
  return mount(KeptChecksView, {
    props: {
      repositoryId: props.repositoryId,
      state: props.state,
      canMaintain: props.canMaintain ?? false,
    },
    global: {
      plugins: [[VueQueryPlugin, { queryClient }]],
      stubs: { RouterLink: RouterLinkStub },
    },
  })
}

afterEach(() => {
  sent.length = 0
  handler = () => jsonResponse({ items: [] })
})

describe('parseKeptCheckState', () => {
  it('maps lower and upper case state filters and ignores unknown values', () => {
    expect(parseKeptCheckState('active')).toBe('ACTIVE')
    expect(parseKeptCheckState('ACTIVE')).toBe('ACTIVE')
    expect(parseKeptCheckState('retired')).toBe('RETIRED')
    expect(parseKeptCheckState('RETIRED')).toBe('RETIRED')
    expect(parseKeptCheckState('all')).toBeUndefined()
    expect(parseKeptCheckState('invalid')).toBeUndefined()
    expect(parseKeptCheckState(undefined)).toBeUndefined()
  })
})

describe('KeptChecksView', () => {
  it('asks for a repository without fetching when none is selected', async () => {
    const wrapper = mountView({ repositoryId: undefined, canMaintain: true })
    await flushPromises()
    expect(wrapper.text()).toContain('Choose a repository.')
    expect(sent).toHaveLength(0)
  })

  it('lists active and retired checks with profile, scenario, provenance, and timestamps', async () => {
    const active = sampleCheck()
    const retired = sampleCheck({
      check_id: '01950000-0000-7000-8000-000000000011',
      state: 'RETIRED',
      title: 'Legacy cache invalidation check',
      profile_name: 'node-tests',
      source_change_id: null,
      source_change_number: 305,
      retired_by: 'bob',
      retired_reason: 'Endpoint removed in PR #450',
      retired_at: '2026-04-02T15:30:00Z',
    })
    handler = () => jsonResponse({ items: [active, retired] })

    const wrapper = mountView({ repositoryId: 7, canMaintain: false })
    await flushPromises()

    expect(sent).toHaveLength(1)
    expect(sent[0]?.url).toMatch(/\/v1\/repositories\/7\/kept-checks$/)

    const text = wrapper.text()
    expect(text).toContain('Prevent duplicate order charge on retry')
    expect(text).toContain('rust-tests')
    expect(text).toContain('idempotency')
    expect(text).toContain('crates/orders/**')
    expect(text).toContain('Saved by alice')
    expect(text).toContain('PR #412')
    expect(text).toContain('01950000-0000-7000-8000-000000000003')
    expect(text).toContain('idempotent_charge_retry')
    expect(text).toContain('Retrying a charge with the same key must charge once')
    expect(text).toContain('1 expectation')
    expect(text).toContain('seed-42')
    expect(text).toContain('abcdef1234')

    expect(text).toContain('Legacy cache invalidation check')
    expect(text).toContain('Retired by bob')
    expect(text).toContain('Endpoint removed in PR #450')

    const links = wrapper.findAll('a').map((a) => a.attributes('href'))
    expect(links).toContain('/changes/19')
    expect(links).toContain('/runs/01950000-0000-7000-8000-000000000001')
  })

  it('passes state filter query parameter and displays state-specific empty states', async () => {
    handler = () => jsonResponse({ items: [] })

    const wrapper = mountView({ repositoryId: 7, state: 'ACTIVE' })
    await flushPromises()
    expect(sent[0]?.url).toContain('/v1/repositories/7/kept-checks?state=ACTIVE')
    expect(wrapper.text()).toContain('No active kept checks for this repository.')

    await wrapper.setProps({ state: 'RETIRED' })
    await flushPromises()
    expect(sent[1]?.url).toContain('/v1/repositories/7/kept-checks?state=RETIRED')
    expect(wrapper.text()).toContain('No retired kept checks for this repository.')

    await wrapper.setProps({ state: undefined })
    await flushPromises()
    expect(sent[2]?.url).toMatch(/\/v1\/repositories\/7\/kept-checks$/)
    expect(wrapper.text()).toContain('No kept checks for this repository.')
  })

  it('shows an error notice when loading kept checks fails', async () => {
    handler = () =>
      jsonResponse({ error: { code: 'FORBIDDEN', message: 'repository not readable' } }, 403)

    const wrapper = mountView({ repositoryId: 7 })
    await flushPromises()
    expect(wrapper.text()).toContain('No kept checks to show')
    expect(wrapper.text()).toContain('repository not readable')
  })

  it('gates retire and create actions to maintainers and hides retire on retired checks', async () => {
    const repo = { id: 7, connection_id: 'gh', full_name: 'acme/orders' }
    const makeMe = (role: Schemas['ApiRole']): Schemas['Me'] => ({
      actor: 'user',
      admin: false,
      instances: [],
      kind: 'session',
      repositories: [{ repository: repo, role }],
      tenant_id: 'default',
    })
    expect(can(makeMe('reader'), 'maintainer', 7)).toBe(false)
    expect(can(makeMe('triage'), 'maintainer', 7)).toBe(false)
    expect(can(makeMe('writer'), 'maintainer', 7)).toBe(false)
    expect(can(makeMe('maintainer'), 'maintainer', 7)).toBe(true)

    handler = () =>
      jsonResponse({
        items: [
          sampleCheck({ check_id: '01950000-0000-7000-8000-000000000020', state: 'ACTIVE' }),
          sampleCheck({ check_id: '01950000-0000-7000-8000-000000000021', state: 'RETIRED' }),
        ],
      })

    const readerView = mountView({ repositoryId: 7, canMaintain: false })
    await flushPromises()
    expect(readerView.text()).not.toContain('Save a kept check from a run')
    expect(readerView.findAll('button').filter((b) => b.text() === 'Retire')).toHaveLength(0)

    const maintainerView = mountView({ repositoryId: 7, canMaintain: true })
    await flushPromises()
    expect(maintainerView.text()).toContain('Save a kept check from a run')
    // Only the active check gets a Retire button, never the retired one.
    expect(maintainerView.findAll('button').filter((b) => b.text() === 'Retire')).toHaveLength(1)
  })

  it('retires an active check with confirmation, idempotency key, retry stability, and cache invalidation', async () => {
    let retired = false
    let failFirstRetire = true
    const checkId = '01950000-0000-7000-8000-000000000030'

    handler = (_req, recorded) => {
      if (recorded.method === 'GET') {
        return jsonResponse({
          items: [
            sampleCheck({
              check_id: checkId,
              state: retired ? 'RETIRED' : 'ACTIVE',
              retired_by: retired ? 'alice' : null,
              retired_reason: retired ? 'replaced by integration suite' : null,
              retired_at: retired ? '2026-04-03T10:00:00Z' : null,
            }),
          ],
        })
      }
      if (failFirstRetire) {
        failFirstRetire = false
        return jsonResponse(
          { error: { code: 'DEPENDENCY_UNAVAILABLE', message: 'storage busy' } },
          503,
        )
      }
      retired = true
      return jsonResponse({ check_id: checkId, state: 'RETIRED', already_retired: false })
    }

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries')
    const wrapper = mountView({ repositoryId: 7, canMaintain: true, queryClient })
    await flushPromises()

    // Open confirmation and cancel cleanly without sending a POST.
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Retire')!
      .trigger('click')
    expect(wrapper.find('button[type="submit"]').attributes('disabled')).toBeDefined()
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Cancel')!
      .trigger('click')
    expect(sent.filter((r) => r.method === 'POST')).toHaveLength(0)

    // Re-open, enter reason, submit once (fails 503), retry with whitespace tweak (same key).
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Retire')!
      .trigger('click')
    const textarea = wrapper.find(`#retire-reason-${checkId}`)
    const retireForm = () =>
      wrapper.findAll('form').find((f) => f.find(`#retire-reason-${checkId}`).exists())!
    await textarea.setValue('replaced by integration suite')
    await retireForm().trigger('submit')
    await flushPromises()
    expect(wrapper.text()).toContain('Not retired')
    expect(wrapper.text()).toContain('storage busy')

    // Whitespace-only edit keeps the exact same idempotency key on retry.
    await textarea.setValue('  replaced by integration suite  ')
    await retireForm().trigger('submit')
    await flushPromises()

    const posts = sent.filter((r) => r.method === 'POST')
    expect(posts).toHaveLength(2)
    expect(posts[0]?.url).toContain(`/v1/kept-checks/${checkId}/retire`)
    expect(posts[0]?.body).toEqual({ reason: 'replaced by integration suite' })
    expect(posts[0]?.key).toMatch(/^[0-9a-f-]{36}$/)
    expect(posts[1]?.key).toBe(posts[0]?.key)

    // Cache invalidation targets only the kept-checks query family and refetches the list.
    expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: ['kept-checks'] })
    const gets = sent.filter((r) => r.method === 'GET')
    expect(gets.length).toBeGreaterThanOrEqual(2)
    expect(wrapper.text()).toContain('Retired by alice')
    expect(wrapper.text()).toContain('replaced by integration suite')
  })

  it('rotates the idempotency key when the retire reason text changes', async () => {
    const checkId = '01950000-0000-7000-8000-000000000031'
    handler = (_req, recorded) => {
      if (recorded.method === 'GET') {
        return jsonResponse({ items: [sampleCheck({ check_id: checkId, state: 'ACTIVE' })] })
      }
      return jsonResponse({ error: { code: 'DEPENDENCY_UNAVAILABLE', message: 'retry' } }, 503)
    }

    const wrapper = mountView({ repositoryId: 7, canMaintain: true })
    await flushPromises()

    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'Retire')!
      .trigger('click')
    const textarea = wrapper.find(`#retire-reason-${checkId}`)
    const retireForm = () =>
      wrapper.findAll('form').find((f) => f.find(`#retire-reason-${checkId}`).exists())!

    await textarea.setValue('first reason')
    await retireForm().trigger('submit')
    await flushPromises()

    await textarea.setValue('updated reason')
    await retireForm().trigger('submit')
    await flushPromises()

    const posts = sent.filter((r) => r.method === 'POST')
    expect(posts).toHaveLength(2)
    expect(posts[0]?.key).toMatch(/^[0-9a-f-]{36}$/)
    expect(posts[1]?.key).toMatch(/^[0-9a-f-]{36}$/)
    expect(posts[1]?.key).not.toBe(posts[0]?.key)
    expect(posts[1]?.body).toEqual({ reason: 'updated reason' })
  })

  it('creates a kept check with Idempotency-Key, scope paths, deduplicated notice, and cache invalidation', async () => {
    const created = sampleCheck({
      check_id: '01950000-0000-7000-8000-000000000040',
      title: 'Saved via form',
    })
    let items: Schemas['KeptCheck'][] = []

    handler = (_req, recorded) => {
      if (recorded.method === 'GET') {
        return jsonResponse({ items })
      }
      items = [created]
      return jsonResponse({ check: created, deduplicated: true }, 201)
    }

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries')
    const wrapper = mountView({ repositoryId: 7, canMaintain: true, queryClient })
    await flushPromises()

    await wrapper.find('#kept-check-run-id').setValue('01950000-0000-7000-8000-000000000001')
    await wrapper.find('#kept-check-finding-id').setValue('01950000-0000-7000-8000-000000000003')
    await wrapper.find('#kept-check-scope').setValue('crates/orders/**\n\n  crates/pay/** ')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    const posts = sent.filter((r) => r.method === 'POST')
    expect(posts).toHaveLength(1)
    expect(posts[0]?.url).toContain('/v1/repositories/7/kept-checks')
    expect(posts[0]?.key).toMatch(/^[0-9a-f-]{36}$/)
    expect(posts[0]?.body).toEqual({
      run_id: '01950000-0000-7000-8000-000000000001',
      finding_id: '01950000-0000-7000-8000-000000000003',
      scope_paths: ['crates/orders/**', 'crates/pay/**'],
    })
    expect(invalidateSpy).toHaveBeenCalledWith({ queryKey: ['kept-checks'] })
    expect(wrapper.text()).toContain('An equivalent active check already exists and was reused.')
    expect(wrapper.text()).toContain('Saved via form')
  })
})
