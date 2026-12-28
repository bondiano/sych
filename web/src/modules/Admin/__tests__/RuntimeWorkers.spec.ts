import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query'
import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { defineComponent } from 'vue'

import type { Schemas } from '@/modules/Api'

interface RecordedRequest {
  method: string
  url: string
  key: string | null
  body: unknown
}

const sent: RecordedRequest[] = []
const replies: Response[] = []

vi.stubGlobal(
  'fetch',
  vi.fn(async (request: Request) => {
    const body = request.method === 'POST' ? await request.json() : null
    sent.push({
      method: request.method,
      url: request.url,
      key: request.headers.get('idempotency-key'),
      body,
    })
    return (
      replies.shift() ??
      new Response(JSON.stringify({ items: [] }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    )
  }),
)

// The OpenAPI client binds `fetch` on module load, so import module code after stubbing `fetch`.
const { useAssignments, useEnvironments, useWorkers } = await import('../queries')
const { default: AssignmentsTable } = await import('../ui/AssignmentsTable.vue')
const { default: EnvironmentsTable } = await import('../ui/EnvironmentsTable.vue')
const { default: RegisterWorkerForm } = await import('../ui/RegisterWorkerForm.vue')
const { default: WorkersTable } = await import('../ui/WorkersTable.vue')

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

function sampleWorker(
  overrides: Partial<Schemas['WorkerRegistration']> = {},
): Schemas['WorkerRegistration'] {
  return {
    worker_id: '01950000-0000-7000-8000-000000000001',
    tenant_id: 'default',
    name: 'ci-runner-01',
    profiles: ['rust-tests', 'browser-smoke'],
    platforms: ['linux/amd64'],
    capacity: 4,
    status: 'ACTIVE',
    last_heartbeat_at: 1_800_000_120,
    created_by: 'alice',
    created_at: 1_800_000_000,
    revoked_at: null,
    revoked_by: null,
    revoked_reason: null,
    ...overrides,
  }
}

function sampleEnvironment(
  overrides: Partial<Schemas['EnvironmentTemplateRecord']> = {},
): Schemas['EnvironmentTemplateRecord'] {
  return {
    environment_id: 'sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
    tenant_id: 'default',
    access_scope: 'repo:acme/orders',
    profile_name: 'rust-tests',
    recipe_name: 'cargo-nextest',
    image: 'ghcr.io/acme/rust:1.86',
    platform: 'linux/amd64',
    seed: null,
    state: 'READY',
    prep_duration_ms: 4_500,
    reuse_count: 12,
    created_at: 1_800_000_000,
    last_used_at: 1_800_005_000,
    expires_at: 1_800_086_400,
    schema_version: 1,
    ...overrides,
  }
}

function sampleAssignment(
  overrides: Partial<Schemas['CheckAssignment']> = {},
): Schemas['CheckAssignment'] {
  return {
    assignment_id: '01950000-0000-7000-8000-000000000010',
    tenant_id: 'default',
    access_scope: 'repo:acme/orders',
    run_id: '01950000-0000-7000-8000-000000000099',
    change_id: 42,
    generation: 2,
    parent_job_id: 7,
    parent_lease_epoch: 1,
    profile_name: 'rust-tests',
    scenario_id: 'checkout-idempotency',
    side: 'HEAD',
    commit_oid: '1111111111111111111111111111111111111111',
    environment_id: 'sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
    platform: 'linux/amd64',
    input_digest: 'sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    seed: null,
    state: 'CLAIMED',
    worker_id: '01950000-0000-7000-8000-000000000001',
    lease_epoch: 3,
    lease_until: 1_800_000_300,
    attempts: 1,
    max_attempts: 3,
    deadline: 1_800_000_900,
    created_at: 1_800_000_000,
    finished_at: null,
    error: null,
    schema_version: 1,
    ...overrides,
  }
}

const RouterLinkStub = {
  props: ['to'],
  template: '<a :href="to"><slot /></a>',
}

function queryClient() {
  return new QueryClient({
    defaultOptions: { queries: { retry: false } },
  })
}

afterEach(() => {
  sent.length = 0
  replies.length = 0
  vi.restoreAllMocks()
})

describe('RegisterWorkerForm', () => {
  it('validates input, registers a worker with an idempotency key, shows the one-time token and supports copy/dismiss', async () => {
    const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    })

    const qc = queryClient()
    const invalidate = vi.spyOn(qc, 'invalidateQueries')
    const registered = sampleWorker({ name: 'gpu-worker-1', capacity: 2 })
    const secret = 'sychw_deadbeef0123456789abcdef'
    replies.push(jsonResponse({ worker: registered, token: secret }, 201))

    const wrapper = mount(RegisterWorkerForm, {
      global: { plugins: [[VueQueryPlugin, { queryClient: qc }]] },
    })

    expect(wrapper.find('button[type=submit]').attributes('disabled')).toBeDefined()
    await wrapper.find('#worker-name').setValue(' gpu-worker-1 ')
    await wrapper.find('#worker-profiles').setValue('rust-tests, browser-smoke, rust-tests')
    await wrapper.find('#worker-platforms').setValue('linux/amd64, linux/arm64')
    await wrapper.find('#worker-capacity').setValue('0')
    expect(wrapper.find('button[type=submit]').attributes('disabled')).toBeDefined()

    await wrapper.find('#worker-capacity').setValue('2')
    expect(wrapper.find('button[type=submit]').attributes('disabled')).toBeUndefined()

    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(sent).toHaveLength(1)
    expect(sent[0]?.url).toContain('/v1/admin/workers')
    expect(sent[0]?.key).toMatch(/^[0-9a-f-]{36}$/)
    expect(sent[0]?.body).toEqual({
      name: 'gpu-worker-1',
      profiles: ['rust-tests', 'browser-smoke'],
      platforms: ['linux/amd64', 'linux/arm64'],
      capacity: 2,
    })
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['admin', 'workers'] })

    expect(wrapper.text()).toContain('Worker gpu-worker-1 registered')
    expect(wrapper.text()).toContain('shown once')
    expect(wrapper.text()).toContain(secret)

    const copyBtn = wrapper.findAll('button').find((b) => b.text() === 'Copy token')
    expect(copyBtn).toBeDefined()
    await copyBtn!.trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenCalledWith(secret)
    expect(wrapper.text()).toContain('Copied')

    const dismissBtn = wrapper.findAll('button').find((b) => b.text() === 'I have copied it')
    await dismissBtn!.trigger('click')
    expect(wrapper.text()).not.toContain(secret)
  })

  it('reuses the idempotency key when retrying a failed registration and shows the error', async () => {
    replies.push(
      jsonResponse({ error: { code: 'DEPENDENCY_UNAVAILABLE', message: 'storage down' } }, 503),
      jsonResponse({ worker: sampleWorker(), token: 'sychw_retry_token' }, 201),
    )

    const wrapper = mount(RegisterWorkerForm, {
      global: { plugins: [[VueQueryPlugin, { queryClient: queryClient() }]] },
    })

    await wrapper.find('#worker-name').setValue('ci-runner-01')
    await wrapper.find('#worker-profiles').setValue('rust-tests')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(wrapper.text()).toContain('storage down')

    // Whitespace-only edit represents the same request body and must keep the same key.
    await wrapper.find('#worker-name').setValue(' ci-runner-01 ')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(sent).toHaveLength(2)
    expect(sent[0]?.key).toBeTruthy()
    expect(sent[1]?.key).toBe(sent[0]?.key)
    expect(wrapper.text()).toContain('sychw_retry_token')
  })

  it('handles clipboard failure gracefully', async () => {
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: vi.fn<(text: string) => Promise<void>>().mockRejectedValue(new Error('blocked')),
      },
    })
    replies.push(jsonResponse({ worker: sampleWorker(), token: 'sychw_fallback' }, 201))

    const wrapper = mount(RegisterWorkerForm, {
      global: { plugins: [[VueQueryPlugin, { queryClient: queryClient() }]] },
    })
    await wrapper.find('#worker-name').setValue('ci-runner-01')
    await wrapper.find('#worker-profiles').setValue('rust-tests')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    const copyBtn = wrapper.findAll('button').find((b) => b.text() === 'Copy token')
    await copyBtn!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Select the token to copy')
  })
})

describe('WorkersTable', () => {
  it('lists workers with capabilities, status and revoked metadata, and drains an active worker', async () => {
    const qc = queryClient()
    const invalidate = vi.spyOn(qc, 'invalidateQueries')
    const active = sampleWorker()
    const draining = sampleWorker({
      worker_id: '01950000-0000-7000-8000-000000000002',
      name: 'ci-runner-02',
      status: 'DRAINING',
    })
    const revoked = sampleWorker({
      worker_id: '01950000-0000-7000-8000-000000000003',
      name: 'ci-runner-03',
      status: 'REVOKED',
      revoked_at: 1_800_000_500,
      revoked_by: 'bob',
      revoked_reason: 'host retired',
    })

    replies.push(jsonResponse({ ...active, status: 'DRAINING' }, 200))

    const wrapper = mount(WorkersTable, {
      props: { workers: [active, draining, revoked] },
      global: { plugins: [[VueQueryPlugin, { queryClient: qc }]] },
    })

    const text = wrapper.text()
    expect(text).toContain('ci-runner-01')
    expect(text).toContain('rust-tests, browser-smoke')
    expect(text).toContain('linux/amd64')
    expect(text).toContain('host retired')

    // Only ACTIVE workers have a Drain button; REVOKED workers have neither Drain nor Revoke.
    const drainButtons = wrapper.findAll('button').filter((b) => b.text() === 'Drain')
    const revokeButtons = wrapper.findAll('button').filter((b) => b.text() === 'Revoke')
    expect(drainButtons).toHaveLength(1)
    expect(revokeButtons).toHaveLength(2)

    await drainButtons[0]!.trigger('click')
    await flushPromises()

    expect(sent).toHaveLength(1)
    expect(sent[0]?.url).toContain(`/v1/admin/workers/${active.worker_id}/drain`)
    expect(sent[0]?.key).toMatch(/^[0-9a-f-]{36}$/)
    expect(sent[0]?.body).toEqual({})
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['admin', 'workers'] })
  })

  it('requires confirmation and a non-empty reason to revoke a worker, invalidates workers and assignments, and reports reclaimed assignments', async () => {
    const qc = queryClient()
    const invalidate = vi.spyOn(qc, 'invalidateQueries')
    const worker = sampleWorker()
    replies.push(
      jsonResponse({ error: { code: 'DEPENDENCY_UNAVAILABLE', message: 'db busy' } }, 503),
      jsonResponse(
        {
          worker: { ...worker, status: 'REVOKED', revoked_reason: 'token leaked' },
          reclaimed_assignments: 2,
        },
        200,
      ),
    )

    const wrapper = mount(WorkersTable, {
      props: { workers: [worker] },
      global: { plugins: [[VueQueryPlugin, { queryClient: qc }]] },
    })

    const revokeBtn = wrapper.findAll('button').find((b) => b.text() === 'Revoke')
    await revokeBtn!.trigger('click')

    const confirmBtn = wrapper.find('button[type=submit]')
    expect(confirmBtn.attributes('disabled')).toBeDefined()

    await wrapper.find('#revoke-worker-reason').setValue(' token leaked ')
    expect(confirmBtn.attributes('disabled')).toBeUndefined()

    await wrapper.find('form').trigger('submit')
    await flushPromises()
    expect(wrapper.text()).toContain('db busy')

    // Retry with the same trimmed reason must preserve the idempotency key.
    await wrapper.find('#revoke-worker-reason').setValue('token leaked')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(sent).toHaveLength(2)
    expect(sent[0]?.url).toContain(`/v1/admin/workers/${worker.worker_id}/revoke`)
    expect(sent[0]?.body).toEqual({ reason: 'token leaked' })
    expect(sent[1]?.key).toBe(sent[0]?.key)
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['admin', 'workers'] })
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['admin', 'assignments'] })
    expect(wrapper.text()).toContain('2 active assignments reclaimed')
  })

  it('shows an error notice when draining fails and renders empty state when there are no workers', async () => {
    replies.push(jsonResponse({ error: { code: 'FORBIDDEN', message: 'operator only' } }, 403))
    const wrapper = mount(WorkersTable, {
      props: { workers: [sampleWorker()] },
      global: { plugins: [[VueQueryPlugin, { queryClient: queryClient() }]] },
    })
    const drainBtn = wrapper.findAll('button').find((b) => b.text() === 'Drain')
    await drainBtn!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('Worker not drained')
    expect(wrapper.text()).toContain('operator only')

    const empty = mount(WorkersTable, {
      props: { workers: [] },
      global: { plugins: [[VueQueryPlugin, { queryClient: queryClient() }]] },
    })
    expect(empty.text()).toContain('No remote execution workers are registered.')
  })
})

describe('EnvironmentsTable', () => {
  it('displays scope, recipe, status, truncated digest, reuse count and timing', () => {
    const env = sampleEnvironment()
    const wrapper = mount(EnvironmentsTable, {
      props: { environments: [env] },
    })
    const text = wrapper.text()
    expect(text).toContain('repo:acme/orders')
    expect(text).toContain('cargo-nextest')
    expect(text).toContain('rust-tests')
    expect(text).toContain('ready')
    expect(text).toContain('sha256:0123456789ab')
    expect(text).toContain('12 reuses')
    expect(text).toContain('4.5 s')
    expect(wrapper.find(`[title="${env.environment_id}"]`).exists()).toBe(true)

    const empty = mount(EnvironmentsTable, { props: { environments: [] } })
    expect(empty.text()).toContain('No prepared runtime environments.')
  })
})

describe('AssignmentsTable', () => {
  it('renders assignment metadata, resolves worker names, links runs and displays errors', () => {
    const claimed = sampleAssignment()
    const failed = sampleAssignment({
      assignment_id: '01950000-0000-7000-8000-000000000011',
      state: 'FAILED',
      worker_id: null,
      attempts: 3,
      lease_until: null,
      finished_at: 1_800_000_600,
      error: 'CONTAINER_OOM: killed after 512MB',
    })

    const wrapper = mount(AssignmentsTable, {
      props: {
        assignments: [claimed, failed],
        workerNames: new Map([['01950000-0000-7000-8000-000000000001', 'ci-runner-01']]),
      },
      global: { stubs: { RouterLink: RouterLinkStub } },
    })

    const text = wrapper.text()
    expect(text).toContain('ci-runner-01')
    expect(text).toContain('unassigned')
    expect(text).toContain('checkout-idempotency')
    expect(text).toContain('1 / 3')
    expect(text).toContain('3 / 3')
    expect(text).toContain('CONTAINER_OOM: killed after 512MB')
    expect(wrapper.find(`a[href="/runs/${claimed.run_id}"]`).exists()).toBe(true)

    const empty = mount(AssignmentsTable, {
      props: { assignments: [] },
      global: { stubs: { RouterLink: RouterLinkStub } },
    })
    expect(empty.text()).toContain('No check assignments.')
  })
})

describe('Admin runtime queries', () => {
  it('fetches workers, environments and assignments and surfaces API errors', async () => {
    replies.push(
      jsonResponse({ items: [sampleWorker()] }),
      jsonResponse({ items: [sampleEnvironment()] }),
      jsonResponse({ error: { code: 'FORBIDDEN', message: 'not an operator' } }, 403),
    )

    const Harness = defineComponent({
      setup() {
        const workers = useWorkers()
        const environments = useEnvironments()
        const assignments = useAssignments()
        return { workers, environments, assignments }
      },
      template: `
        <div>
          <span class="w">{{ workers.data.value?.items.length ?? 'loading' }}</span>
          <span class="e">{{ environments.data.value?.items.length ?? 'loading' }}</span>
          <span class="a">{{ assignments.error.value?.message ?? 'ok' }}</span>
        </div>
      `,
    })

    const wrapper = mount(Harness, {
      global: { plugins: [[VueQueryPlugin, { queryClient: queryClient() }]] },
    })
    await flushPromises()

    expect(wrapper.find('.w').text()).toBe('1')
    expect(wrapper.find('.e').text()).toBe('1')
    expect(wrapper.find('.a').text()).toBe('not an operator')
    expect(sent.map((r) => new URL(r.url).pathname)).toEqual([
      '/v1/admin/workers',
      '/v1/admin/environments',
      '/v1/admin/assignments',
    ])
  })
})
