// Isolated, closed-vocabulary Playwright browser executor for Sych (#371).
// Reads one JSON task specification on stdin, executes only approved declarative steps
// against loopback fixture origins in a fresh incognito context, enforces origin/redirect
// isolation and credential masking/omission, and writes one JSON result on stdout.

import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'
import {
  containsSensitiveMaterial,
  formatStepTarget,
  isAllowedOrigin,
  runDeclarativeStep,
  scrubText,
  selectorLooksSensitive,
} from './playwright_steps.mjs'

const DEFAULT_MASK_SELECTORS = [
  'input[type="password"]',
  '[data-sych-sensitive]',
  '[autocomplete="current-password"]',
  '[autocomplete="new-password"]',
  'input[name*="password" i]',
  'input[name*="secret" i]',
  'input[name*="token" i]',
  'input[name*="api_key" i]',
]

function readStdin() {
  return new Promise((resolve, reject) => {
    const chunks = []
    process.stdin.on('data', (c) => chunks.push(c))
    process.stdin.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')))
    process.stdin.on('error', reject)
  })
}

async function loadPlaywright(playwrightCorePath) {
  if (playwrightCorePath) {
    const mod = await import(pathToFileURL(playwrightCorePath).href)
    if (mod?.chromium) return mod
    if (mod?.default?.chromium) return mod.default
  }
  const mod = await import('playwright-core')
  if (mod?.chromium) return mod
  if (mod?.default?.chromium) return mod.default
  throw new Error('playwright-core module did not export chromium')
}

function resolveExecutable(explicitPath, chromium) {
  const candidates = [
    explicitPath,
    process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
    process.env.CHROME_BIN,
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
  ].filter(Boolean)

  for (const c of candidates) {
    if (fs.existsSync(c)) return c
  }
  try {
    const pw = chromium.executablePath()
    if (pw && fs.existsSync(pw)) return pw
  } catch {
    // Handled below as browser unavailable.
  }
  return null
}

function fail(gap_code, gap_detail) {
  process.stdout.write(JSON.stringify({ ok: false, gap_code, gap_detail }))
}

async function main() {
  const cfg = JSON.parse(await readStdin())
  const deadline = Date.now() + Number(cfg.timeout_ms || 15000)
  const remainingMs = () => Math.max(250, deadline - Date.now())

  let pw
  try {
    pw = await loadPlaywright(cfg.playwright_core_path)
  } catch (err) {
    return fail('BROWSER_UNAVAILABLE', `playwright-core unavailable: ${err?.message || err}`)
  }

  const executablePath = resolveExecutable(cfg.executable_path, pw.chromium)
  if (!executablePath) {
    return fail('BROWSER_UNAVAILABLE', 'no headless Chromium executable found')
  }

  const sensitiveValues = []
  const maskSelectors = new Set([...DEFAULT_MASK_SELECTORS, ...(cfg.mask_selectors || [])])
  for (const step of cfg.steps || []) {
    if (step.action === 'fill' && (step.sensitive || selectorLooksSensitive(step.selector))) {
      if (typeof step.value === 'string' && step.value.length > 0) sensitiveValues.push(step.value)
      if (step.selector) maskSelectors.add(step.selector)
    }
  }

  let browser
  try {
    browser = await pw.chromium.launch({
      headless: true,
      executablePath,
      args: [
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--disable-background-networking',
        '--disable-default-apps',
        '--disable-sync',
        '--metrics-recording-only',
        '--no-first-run',
      ],
    })
  } catch (err) {
    return fail('BROWSER_UNAVAILABLE', `failed to launch headless browser: ${err?.message || err}`)
  }

  const events = []
  const artifacts = []
  const consoleLines = []
  let consoleBytes = 0
  let sawSecretMaterial = sensitiveValues.length > 0
  const offOriginBlocks = []
  const offOriginRedirects = []
  let firstDivergent = null
  let passed = true
  let stepsCompleted = 0
  let finalPath = '/'
  let explicitScreenshotCount = 0

  try {
    const context = await browser.newContext({
      viewport: cfg.viewport || { width: 1280, height: 720 },
      locale: cfg.locale || 'en-US',
      timezoneId: cfg.timezone || 'UTC',
      storageState: undefined,
      serviceWorkers: 'block',
    })
    context.setDefaultTimeout(remainingMs())
    context.setDefaultNavigationTimeout(remainingMs())

    await context.route('**/*', async (route) => {
      const reqUrl = route.request().url()
      if (reqUrl === 'about:blank' || isAllowedOrigin(reqUrl, cfg.allowed_origins)) {
        await route.continue()
        return
      }
      let originLabel = 'off-origin'
      try {
        originLabel = new URL(reqUrl).origin
      } catch {
        // Keep generic label.
      }
      offOriginBlocks.push({
        origin: originLabel,
        isNavigation: route.request().isNavigationRequest(),
      })
      await route.abort('blockedbyclient')
    })

    if (cfg.capture_trace) {
      await context.tracing.start({ screenshots: false, snapshots: false, sources: false })
    }

    const page = await context.newPage()

    page.on('response', (resp) => {
      if (resp.status() >= 300 && resp.status() < 400) {
        const loc = resp.headers()['location']
        if (loc) {
          try {
            const resolved = new URL(loc, resp.url())
            if (!isAllowedOrigin(resolved.href, cfg.allowed_origins)) {
              offOriginRedirects.push(resolved.origin)
            }
          } catch {
            offOriginRedirects.push('invalid-redirect-target')
          }
        }
      }
    })

    const pushLog = (kind, rawText) => {
      if (containsSensitiveMaterial(rawText, sensitiveValues)) sawSecretMaterial = true
      const line = `[${kind}] ${scrubText(rawText, sensitiveValues)}`
      const size = Buffer.byteLength(line + '\n', 'utf8')
      if (consoleBytes + size <= Number(cfg.max_output_bytes || 65536)) {
        consoleLines.push(line)
        consoleBytes += size
      }
    }

    page.on('console', (msg) => pushLog(`console.${msg.type()}`, msg.text()))
    page.on('pageerror', (err) => pushLog('pageerror', err?.message || String(err)))
    page.on('dialog', async (dialog) => {
      pushLog('dialog', dialog.message())
      await dialog.dismiss()
    })

    const checkOriginSafe = () => {
      if (offOriginRedirects.length > 0) {
        return `off-origin redirect blocked to ${offOriginRedirects[0]}`
      }
      const navBlock = offOriginBlocks.find((b) => b.isNavigation)
      if (navBlock) return `off-origin navigation blocked to ${navBlock.origin}`
      const cur = page.url()
      if (cur && cur !== 'about:blank' && !isAllowedOrigin(cur, cfg.allowed_origins)) {
        let originLabel = 'off-origin'
        try {
          originLabel = new URL(cur).origin
        } catch {
          // Keep generic label.
        }
        return `page left approved origin for ${originLabel}`
      }
      return null
    }

    const scanUnmaskedVisibleText = async () => {
      const selectors = Array.from(maskSelectors)
      return await page.evaluate((maskList) => {
        const isMasked = (el) => {
          if (!el || el.nodeType !== Node.ELEMENT_NODE) return false
          for (const sel of maskList) {
            try {
              if (el.matches(sel) || el.closest(sel)) return true
            } catch {
              // Ignore non-standard selector in DOM scan.
            }
          }
          return false
        }
        if (!document.body) return ''
        const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT)
        const parts = []
        let node
        while ((node = walker.nextNode())) {
          const parent = node.parentElement
          if (!parent || isMasked(parent)) continue
          const style = window.getComputedStyle(parent)
          if (style.display === 'none' || style.visibility === 'hidden') continue
          const t = (node.nodeValue || '').trim()
          if (t) parts.push(t)
        }
        return parts.join('\n')
      }, selectors)
    }

    const captureSafeScreenshot = async (name) => {
      if (!cfg.capture_screenshots) {
        artifacts.push({
          name: `${name}.png`,
          kind: 'screenshot',
          content_type: 'image/png',
          status: 'OMITTED',
          redacted: false,
          omitted_reason: 'SCREENSHOT_CAPTURE_DISABLED',
        })
        return
      }
      const visibleUnmasked = await scanUnmaskedVisibleText()
      if (containsSensitiveMaterial(visibleUnmasked, sensitiveValues)) {
        sawSecretMaterial = true
        artifacts.push({
          name: `${name}.png`,
          kind: 'screenshot',
          content_type: 'image/png',
          status: 'OMITTED',
          redacted: false,
          omitted_reason:
            'OMITTED_UNREDACTABLE_SCREENSHOT: sensitive credential text was rendered outside masked selectors',
        })
        return
      }
      const fileName = `${name}.png`
      const fullPath = path.join(cfg.artifacts_dir, fileName)
      const maskLocators = Array.from(maskSelectors).map((sel) => page.locator(sel))
      await page.screenshot({
        path: fullPath,
        mask: maskLocators,
        animations: 'disabled',
        fullPage: false,
        timeout: Math.min(remainingMs(), 5000),
      })
      const stat = fs.statSync(fullPath)
      if (stat.size > Number(cfg.max_artifact_bytes || 2 * 1024 * 1024)) {
        fs.unlinkSync(fullPath)
        artifacts.push({
          name: fileName,
          kind: 'screenshot',
          content_type: 'image/png',
          status: 'OMITTED',
          redacted: false,
          omitted_reason: `ARTIFACT_SIZE_LIMIT_EXCEEDED: screenshot (${stat.size} bytes) exceeded max_artifact_bytes`,
        })
        return
      }
      artifacts.push({
        name: fileName,
        kind: 'screenshot',
        content_type: 'image/png',
        status: 'STORED',
        file_name: fileName,
        redacted: true,
      })
    }

    const stepCtx = {
      cfg,
      page,
      remainingMs,
      sensitiveValues,
      checkOriginSafe,
      captureSafeScreenshot,
      markSecretSeen: () => {
        sawSecretMaterial = true
      },
      onExplicitScreenshot: () => {
        explicitScreenshotCount += 1
      },
    }

    for (let i = 0; i < (cfg.steps || []).length; i++) {
      const step = cfg.steps[i]
      const index = i + 1
      const stepName = `step ${index}: ${step.action} (${formatStepTarget(step)})`
      if (Date.now() > deadline) {
        return fail('TIMEOUT', `browser scenario exceeded ${cfg.timeout_ms} ms before ${stepName}`)
      }
      try {
        const res = await runDeclarativeStep(stepCtx, step, index)
        if (res.gap) return fail(res.gap.gap_code, res.gap.gap_detail)
        if (res.event) events.push(res.event)
        if (res.passed) {
          stepsCompleted = index
        } else {
          passed = false
          firstDivergent = res.divergent
          break
        }
      } catch (err) {
        const originViolation = checkOriginSafe()
        if (originViolation) return fail('OFF_ORIGIN_REDIRECT', originViolation)
        const msg = scrubText(err?.message || String(err), sensitiveValues)
        return fail('UNREACHABLE_FIXTURE', `${stepName} failed: ${msg}`)
      }
    }

    try {
      const curUrl = page.url()
      if (curUrl && curUrl !== 'about:blank') finalPath = new URL(curUrl).pathname
    } catch {
      // Keep default finalPath.
    }

    if (cfg.capture_screenshots && explicitScreenshotCount === 0) {
      await captureSafeScreenshot('final')
    }

    if (cfg.capture_trace) {
      const visibleUnmasked = await scanUnmaskedVisibleText().catch(() => '')
      if (containsSensitiveMaterial(visibleUnmasked, sensitiveValues)) sawSecretMaterial = true
      if (sawSecretMaterial) {
        await context.tracing.stop()
        artifacts.push({
          name: 'trace.zip',
          kind: 'trace',
          content_type: 'application/zip',
          status: 'OMITTED',
          redacted: false,
          omitted_reason:
            'OMITTED_UNREDACTABLE_TRACE: test credentials or secret patterns were present in the scenario or page',
        })
      } else {
        const traceName = 'trace.zip'
        const tracePath = path.join(cfg.artifacts_dir, traceName)
        await context.tracing.stop({ path: tracePath })
        const stat = fs.statSync(tracePath)
        if (stat.size > Number(cfg.max_artifact_bytes || 2 * 1024 * 1024)) {
          fs.unlinkSync(tracePath)
          artifacts.push({
            name: traceName,
            kind: 'trace',
            content_type: 'application/zip',
            status: 'OMITTED',
            redacted: false,
            omitted_reason: `ARTIFACT_SIZE_LIMIT_EXCEEDED: trace (${stat.size} bytes) exceeded max_artifact_bytes`,
          })
        } else {
          artifacts.push({
            name: traceName,
            kind: 'trace',
            content_type: 'application/zip',
            status: 'STORED',
            file_name: traceName,
            redacted: true,
          })
        }
      }
    }

    if (consoleLines.length > 0) {
      const logName = 'console.log'
      fs.writeFileSync(path.join(cfg.artifacts_dir, logName), consoleLines.join('\n') + '\n', 'utf8')
      artifacts.push({
        name: logName,
        kind: 'console_log',
        content_type: 'text/plain; charset=utf-8',
        status: 'STORED',
        file_name: logName,
        redacted: true,
      })
    }

    await context.close()
    process.stdout.write(
      JSON.stringify({
        ok: true,
        passed,
        steps_completed: stepsCompleted,
        total_steps: (cfg.steps || []).length,
        final_path: finalPath,
        first_divergent: firstDivergent,
        blocked_off_origin_subresources: offOriginBlocks.length,
        saw_secret_material: sawSecretMaterial,
        events,
        artifacts,
      }),
    )
  } finally {
    await browser.close()
  }
}

main().catch((err) => fail('BROWSER_UNAVAILABLE', String(err?.message || err)))
