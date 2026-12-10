// Pure parts of freshness.mjs: `node --test .github/scripts/freshness.test.mjs`.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'

import {
  MANIFESTS,
  compareVersions,
  flags,
  newestRelease,
  newestStable,
  render,
  source,
  tagPrefix,
} from './freshness.mjs'

const tool = (url, extra = {}) => ({
  name: 't',
  version: '1.2.0',
  targets: { 'x86_64-linux': { url } },
  ...extra,
})
const now = new Date('2026-12-10T00:00:00Z')

test('every pinned tool has a known upstream', () => {
  for (const path of MANIFESTS) {
    for (const t of JSON.parse(readFileSync(path, 'utf8')).tools) {
      assert.notEqual(source(t).kind, 'unknown', `${path} ${t.name}`)
    }
  }
})

test('sources are read off download URLs', () => {
  assert.deepEqual(
    source(
      tool('https://github.com/oxc-project/oxc/releases/download/oxlint_v1.2.0/oxlint.tar.gz'),
    ),
    { kind: 'github', repo: 'oxc-project/oxc', tag: 'oxlint_v1.2.0', prefix: 'oxlint_v' },
  )
  assert.deepEqual(
    source(tool('https://registry.npmjs.org/@sourcegraph/scip-python/-/scip-python-1.2.0.tgz')),
    { kind: 'npm', package: '@sourcegraph/scip-python' },
  )
  assert.deepEqual(
    source(
      tool('https://proxy.golang.org/github.com/scip-code/scip-go/@v/v1.2.0.zip', {
        module: 'github.com/scip-code/scip-go@v1.2.0',
      }),
    ),
    { kind: 'go', module: 'github.com/scip-code/scip-go', repo: 'scip-code/scip-go' },
  )
  assert.deepEqual(
    source(
      tool(
        'https://raw.githubusercontent.com/yannh/kubernetes-json-schema/8f3a9bddccbbf525cf0ec3580f752659011e1fa8/v1.35.12-standalone-strict/',
      ),
    ),
    { kind: 'github-raw', repo: 'yannh/kubernetes-json-schema' },
  )
  assert.equal(source(tool('https://nodejs.org/dist/v26.1.0/node.tar.xz')).kind, 'node')
  assert.equal(source(tool('https://go.dev/dl/go1.27.3.tar.gz')).kind, 'go-toolchain')
  assert.equal(source(tool('https://example.com/t.tar.gz')).kind, 'unknown')
})

test('versions compare by their numbers', () => {
  assert.equal(tagPrefix('v1.7.12', '1.7.12'), 'v')
  assert.equal(tagPrefix('2026-10-19', '2026-10-19'), '')
  assert.equal(compareVersions('1.10.0', '1.9.9'), 1)
  assert.equal(compareVersions('v0.2.9', '0.2.9'), 0)
  assert.equal(compareVersions('2026-10-19', '2026-12-07'), -1)
  assert.equal(newestStable(['12.0.0', '12.16.1', '13.0.0-rc.1', '12.9.0']), '12.16.1')
})

test('the newest release keeps the tag prefix and skips drafts and pre-releases', () => {
  const releases = [
    { tag_name: 'oxlint_v1.97.0', draft: false, prerelease: false, published_at: '2026-12-01' },
    { tag_name: 'oxlint_v2.0.0', draft: false, prerelease: true, published_at: '2026-12-05' },
    { tag_name: 'oxlint_v1.98.0', draft: true, prerelease: false, published_at: '2026-12-06' },
    { tag_name: 'crates_v9.0.0', draft: false, prerelease: false, published_at: '2026-12-07' },
    { tag_name: 'oxlint_vnext', draft: false, prerelease: false, published_at: '2026-12-08' },
  ]
  assert.deepEqual(newestRelease(releases, 'oxlint_v'), { version: '1.97.0', date: '2026-12-01' })
  assert.equal(newestRelease([], 'v'), null)
})

test('flags: archived, moved, newer and quiet unless a stable exception says so', () => {
  const repo = {
    requested: 'a/t',
    full_name: 'b/t',
    archived: true,
    pushed_at: '2026-01-01T00:00:00Z',
  }
  const latest = { version: '1.3.0', date: '2025-01-01T00:00:00Z' }
  assert.deepEqual(flags(tool('u'), { latest, repo }, now), [
    'archived',
    'moved to b/t',
    'newer 1.3.0',
    'no push for 343 days',
    'no release for 708 days',
  ])
  assert.deepEqual(
    flags(tool('u', { stable_exception: 'finished tool' }), { latest, repo }, now),
    ['archived', 'moved to b/t', 'newer 1.3.0'],
  )
  const fresh = { requested: 'a/t', full_name: 'A/T', archived: false, pushed_at: '2026-12-01' }
  assert.deepEqual(
    flags(tool('u'), { latest: { version: '1.2.0', date: '2026-11-01' }, repo: fresh }, now),
    [],
  )
})

test('the report is ordered and escapes table cells', () => {
  const rows = [
    { manifest: 'servers.json', name: 'pnpm', version: '12.16.1', latest: '12.29.0', flags: ['newer 12.29.0'] },
    { manifest: 'pinned.json', name: 'ruff', version: '0.17.2', latest: undefined, flags: [] },
    { manifest: 'servers.json', name: 'pnpm', version: '12.14.0', latest: 'a|b', flags: [] },
  ]
  const lines = render(rows, now).trim().split('\n')
  assert.equal(lines[0], '## Pinned tool freshness (2026-12-10)')
  assert.match(lines[2], /^3 pinned tools, 1 flagged\./)
  assert.deepEqual(lines.slice(6), [
    '| pinned.json | ruff | 0.17.2 | — | current |',
    '| servers.json | pnpm | 12.14.0 | a\\|b | current |',
    '| servers.json | pnpm | 12.16.1 | 12.29.0 | newer 12.29.0 |',
  ])
})
