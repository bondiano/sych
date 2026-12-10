#!/usr/bin/env node
// Freshness of the tools Sych pins by URL and SHA-256 (#244): Dependabot cannot read these
// manifests, so a weekly run asks each upstream (GitHub releases, npm, the Go module proxy,
// nodejs.org, go.dev) whether the repository was archived or moved, went quiet, or released a
// newer stable version. It reads only and mutates nothing; the workflow owns the tracking issue.
//
// Usage: node .github/scripts/freshness.mjs [--dry-run] [--report-file PATH]
//   --dry-run          print the report only, even with --report-file
//   --report-file PATH also write the Markdown report to PATH
// GITHUB_TOKEN or GH_TOKEN, when set, raises the GitHub API rate limit.
//
// Exit codes:
//   0  every pinned tool is current
//   1  at least one tool is flagged
//   2  invalid usage, or an upstream could not be read: unknown is not current
import { readFile, writeFile } from 'node:fs/promises'
import { fileURLToPath } from 'node:url'

export const MANIFESTS = [
  'pinned.json',
  'custom-rules.json',
  'indexers.json',
  'servers.json',
].map((file) => `crates/sych-adapters/src/tools/${file}`)
const NO_PUSH_DAYS = 90
const NO_RELEASE_DAYS = 365
const DAY_MS = 24 * 60 * 60 * 1000

/** What precedes the version in a release tag: `v`, `oxlint_v` or nothing. */
export function tagPrefix(tag, version) {
  return tag.endsWith(version) ? tag.slice(0, tag.length - version.length) : ''
}

/** Where a pinned tool comes from, read off its download URL. */
export function source(tool) {
  const url = Object.values(tool.targets)[0].url
  const release = url.match(/^https:\/\/github\.com\/([^/]+\/[^/]+)\/releases\/download\/([^/]+)\//)
  if (release) {
    const [, repo, tag] = release
    return { kind: 'github', repo, tag, prefix: tagPrefix(tag, tool.version) }
  }

  // Files pinned to a repository commit (kubernetes-schemas): the repository's health only.
  const raw = url.match(/^https:\/\/raw\.githubusercontent\.com\/([^/]+\/[^/]+)\/[0-9a-f]{40}\//)
  if (raw) {
    return { kind: 'github-raw', repo: raw[1] }
  }

  const npm = url.match(/^https:\/\/registry\.npmjs\.org\/((?:@[^/]+\/)?[^/]+)\/-\//)
  if (npm) {
    return { kind: 'npm', package: npm[1] }
  }

  if (tool.module) {
    const module = tool.module.split('@')[0]
    const parts = module.split('/')
    const repo = parts[0] === 'github.com' ? parts.slice(1, 3).join('/') : undefined
    return { kind: 'go', module, repo }
  }

  if (url.startsWith('https://nodejs.org/dist/')) {
    return { kind: 'node' }
  }

  if (url.startsWith('https://go.dev/dl/')) {
    return { kind: 'go-toolchain' }
  }

  return { kind: 'unknown', url }
}

/** Numeric parts in order: `1.89.0`, `v0.2.9`, `2026-10-19` and `go1.27.3` all compare. */
export function compareVersions(a, b) {
  const parts = (v) => (v.match(/\d+/g) ?? []).map(Number)
  const [x, y] = [parts(a), parts(b)]
  for (let i = 0; i < Math.max(x.length, y.length); i += 1) {
    const d = (x[i] ?? 0) - (y[i] ?? 0)
    if (d !== 0) {
      return Math.sign(d)
    }
  }

  return 0
}

/** The newest stable release whose tag has `prefix` followed by a version. */
export function newestRelease(releases, prefix) {
  return (
    releases
      .filter((r) => !r.draft && !r.prerelease && r.tag_name.startsWith(prefix))
      .filter((r) => /^\d/.test(r.tag_name.slice(prefix.length)))
      .map((r) => ({ version: r.tag_name.slice(prefix.length), date: r.published_at }))
      .sort((a, b) => compareVersions(b.version, a.version))[0] ?? null
  )
}

/** The highest version without a pre-release suffix. */
export function newestStable(versions) {
  return versions.filter((v) => !v.includes('-')).sort((a, b) => compareVersions(b, a))[0]
}

function daysSince(date, now) {
  return Math.floor((now.getTime() - new Date(date).getTime()) / DAY_MS)
}

/**
 * Flags of one tool. `upstream`: `latest` ({version, date} or null), and for a GitHub repository
 * `repo` ({requested, full_name, archived, pushed_at}).
 */
export function flags(tool, upstream, now) {
  const out = []
  const { latest, repo } = upstream
  if (repo?.archived) {
    out.push('archived')
  }

  if (repo && repo.full_name.toLowerCase() !== repo.requested.toLowerCase()) {
    out.push(`moved to ${repo.full_name}`)
  }

  if (latest && compareVersions(latest.version, tool.version) > 0) {
    out.push(`newer ${latest.version}`)
  }

  if (!tool.stable_exception) {
    if (repo && daysSince(repo.pushed_at, now) > NO_PUSH_DAYS) {
      out.push(`no push for ${daysSince(repo.pushed_at, now)} days`)
    }

    if (latest?.date && daysSince(latest.date, now) > NO_RELEASE_DAYS) {
      out.push(`no release for ${daysSince(latest.date, now)} days`)
    }
  }

  return out
}

const cell = (text) => String(text).replaceAll('|', '\\|')

/** One Markdown table, ordered by manifest, tool and version. */
export function render(rows, now) {
  const sorted = [...rows].sort(
    (a, b) =>
      a.manifest.localeCompare(b.manifest) ||
      a.name.localeCompare(b.name) ||
      compareVersions(a.version, b.version),
  )
  const flagged = sorted.filter((r) => r.flags.length > 0).length
  const lines = [
    `## Pinned tool freshness (${now.toISOString().slice(0, 10)})`,
    '',
    `${sorted.length} pinned tools, ${flagged} flagged. A push older than ${NO_PUSH_DAYS} days or a release older than ${NO_RELEASE_DAYS} days is flagged unless the entry has \`stable_exception\`.`,
    '',
    '| Manifest | Tool | Pinned | Latest stable | Flags |',
    '|---|---|---|---|---|',
    ...sorted.map((r) => {
      const cells = [r.manifest, r.name, r.version, r.latest ?? '—', r.flags.join('; ') || 'current']
      return `| ${cells.map(cell).join(' | ')} |`
    }),
  ]
  return `${lines.join('\n')}\n`
}

function client(token) {
  const seen = new Map()
  return (url) => {
    if (!seen.has(url)) {
      const headers = { 'User-Agent': 'sych-freshness' }
      if (url.startsWith('https://api.github.com/')) {
        headers.Accept = 'application/vnd.github+json'
        if (token) {
          headers.Authorization = `Bearer ${token}`
        }
      }

      seen.set(
        url,
        fetch(url, { headers, signal: AbortSignal.timeout(30_000) }).then(async (res) => {
          if (!res.ok) {
            throw new Error(`${url}: HTTP ${res.status}`)
          }

          return res.json()
        }),
      )
    }

    return seen.get(url)
  }
}

async function githubRepo(get, requested) {
  const repo = await get(`https://api.github.com/repos/${requested}`)
  return { requested, full_name: repo.full_name, archived: repo.archived, pushed_at: repo.pushed_at }
}

async function upstreamOf(get, tool) {
  const from = source(tool)
  switch (from.kind) {
    case 'github': {
      const releases = await get(`https://api.github.com/repos/${from.repo}/releases?per_page=100`)
      return {
        latest: newestRelease(releases, from.prefix),
        repo: await githubRepo(get, from.repo),
      }
    }
    case 'github-raw':
      return { latest: null, repo: await githubRepo(get, from.repo) }
    case 'npm': {
      const meta = await get(`https://registry.npmjs.org/${from.package.replace('/', '%2F')}`)
      // `latest` can lag behind a release line (pnpm's platform packages): the newest stable wins.
      const version = newestStable(Object.keys(meta.versions ?? {}))
      const gh = String(meta.repository?.url ?? '').match(/github\.com[/:]([^/]+\/[^/.#]+)/)
      return {
        latest: version ? { version, date: meta.time?.[version] } : null,
        repo: gh ? await githubRepo(get, gh[1]) : undefined,
      }
    }
    case 'go': {
      // The proxy spells an upper-case letter as `!` and its lower case.
      const escaped = from.module.replace(/[A-Z]/g, (c) => `!${c.toLowerCase()}`)
      const latest = await get(`https://proxy.golang.org/${escaped}/@latest`)
      return {
        latest: { version: latest.Version.replace(/^v/, ''), date: latest.Time },
        repo: from.repo ? await githubRepo(get, from.repo) : undefined,
      }
    }
    case 'node': {
      const major = tool.version.split('.')[0]
      const line = (await get('https://nodejs.org/dist/index.json')).filter((r) =>
        r.version.startsWith(`v${major}.`),
      )
      return { latest: line[0] ? { version: line[0].version.slice(1), date: line[0].date } : null }
    }
    case 'go-toolchain': {
      const stable = (await get('https://go.dev/dl/?mode=json')).find((r) => r.stable)
      return { latest: stable ? { version: stable.version.slice(2) } : null }
    }
    default:
      throw new Error(`no upstream known for ${from.url}`)
  }
}

async function main(argv) {
  let dryRun = false
  let reportFile
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === '--dry-run') {
      dryRun = true
    } else if (argv[i] === '--report-file' && argv[i + 1]) {
      reportFile = argv[(i += 1)]
    } else {
      console.error(`usage: freshness.mjs [--dry-run] [--report-file PATH] (got ${argv[i]})`)
      return 2
    }
  }

  const get = client(process.env.GITHUB_TOKEN ?? process.env.GH_TOKEN)
  const now = new Date()
  const rows = []
  const failures = []
  for (const path of MANIFESTS) {
    const manifest = path.split('/').pop()
    for (const tool of JSON.parse(await readFile(path, 'utf8')).tools) {
      try {
        const upstream = await upstreamOf(get, tool)
        rows.push({
          manifest,
          name: tool.name,
          version: tool.version,
          latest: upstream.latest?.version,
          flags: flags(tool, upstream, now),
        })
      } catch (err) {
        failures.push(`${manifest} ${tool.name} ${tool.version}: ${err.message}`)
      }
    }
  }

  let report = render(rows, now)
  if (failures.length > 0) {
    report += `\nNot checked:\n\n${failures.map((f) => `- ${f}`).join('\n')}\n`
  }

  process.stdout.write(report)
  if (reportFile && !dryRun) {
    await writeFile(reportFile, report)
  }

  if (failures.length > 0) {
    return 2
  }

  return rows.some((r) => r.flags.length > 0) ? 1 : 0
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2))
}
