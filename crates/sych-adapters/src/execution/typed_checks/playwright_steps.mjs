// Closed declarative step executor for Sych's isolated Playwright runner (#371).

export const SECRET_REGEX =
  /(?:github_pat_|ghp_|gho_|ghu_|ghs_|ghr_|glpat-|sk-|xoxb-|xoxp-|AKIA|AIza)[A-Za-z0-9_-]{12,}|-----BEGIN [A-Z ]*PRIVATE KEY-----|Bearer\s+[A-Za-z0-9._~+/=-]{12,}/

export function isLoopbackHost(hostname) {
  if (!hostname) return false
  if (hostname === 'localhost' || hostname === '::1' || hostname === '[::1]') {
    return true
  }
  const m = /^127\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(hostname)
  if (!m) return false
  return Number(m[1]) <= 255 && Number(m[2]) <= 255 && Number(m[3]) <= 255
}

export function isAllowedOrigin(rawUrl, allowedOrigins) {
  let parsed
  try {
    parsed = new URL(rawUrl)
  } catch {
    return false
  }
  if (parsed.protocol !== 'http:') return false
  if (parsed.username || parsed.password) return false
  if (!isLoopbackHost(parsed.hostname)) return false

  for (const allowed of allowedOrigins) {
    let a
    try {
      a = new URL(allowed)
    } catch {
      continue
    }
    if (a.protocol !== parsed.protocol || a.hostname !== parsed.hostname) {
      continue
    }
    if (a.port && a.port !== parsed.port) {
      continue
    }
    return true
  }
  return false
}

export function selectorLooksSensitive(selector) {
  const lower = String(selector || '').toLowerCase()
  return (
    lower.includes('password') ||
    lower.includes('passwd') ||
    lower.includes('secret') ||
    lower.includes('token') ||
    lower.includes('api_key') ||
    lower.includes('apikey') ||
    lower.includes('credential')
  )
}

export function containsSensitiveMaterial(text, sensitiveValues) {
  if (!text) return false
  if (SECRET_REGEX.test(text)) return true
  for (const val of sensitiveValues) {
    if (val.length >= 4 && text.includes(val)) {
      return true
    }
  }
  return false
}

export function scrubText(text, sensitiveValues) {
  let out = String(text ?? '')
  for (const val of sensitiveValues) {
    if (val.length >= 4) {
      out = out.split(val).join('[REDACTED]')
    }
  }
  return out.replace(new RegExp(SECRET_REGEX.source, 'g'), '[REDACTED]')
}

export function formatStepTarget(step) {
  switch (step.action) {
    case 'navigate':
      return step.path
    case 'assert_url':
      return step.expected_path
    case 'screenshot':
      return step.name
    default:
      return step.selector || ''
  }
}

export async function runDeclarativeStep(ctx, step, index) {
  const {
    cfg,
    page,
    remainingMs,
    sensitiveValues,
    checkOriginSafe,
    captureSafeScreenshot,
    markSecretSeen,
    onExplicitScreenshot,
  } = ctx
  const stepName = `step ${index}: ${step.action} (${formatStepTarget(step)})`
  const attrs = {
    index,
    action: step.action,
    target: scrubText(formatStepTarget(step), sensitiveValues),
  }

  if (step.action === 'navigate') {
    const target = new URL(step.path, cfg.origin)
    for (const [k, v] of Object.entries(step.query || {})) {
      target.searchParams.append(k, v)
    }
    if (!isAllowedOrigin(target.href, cfg.allowed_origins)) {
      return {
        gap: {
          gap_code: 'REFUSED',
          gap_detail: `navigation target ${target.origin} is outside allowed_origins`,
        },
      }
    }
    try {
      await page.goto(target.href, {
        waitUntil: 'domcontentloaded',
        timeout: remainingMs(),
      })
    } catch (navErr) {
      const originViolation = checkOriginSafe()
      if (originViolation) {
        return { gap: { gap_code: 'OFF_ORIGIN_REDIRECT', gap_detail: originViolation } }
      }
      throw navErr
    }
    const originViolation = checkOriginSafe()
    if (originViolation) {
      return { gap: { gap_code: 'OFF_ORIGIN_REDIRECT', gap_detail: originViolation } }
    }
    attrs.status = 'passed'
    return { event: { name: 'browser_step', attributes: attrs }, passed: true }
  }

  if (step.action === 'fill') {
    const isSens = Boolean(step.sensitive) || selectorLooksSensitive(step.selector)
    await page.locator(step.selector).first().fill(step.value, { timeout: remainingMs() })
    attrs.status = 'passed'
    if (isSens) attrs.redacted = true
    return { event: { name: 'browser_step', attributes: attrs }, passed: true }
  }

  if (step.action === 'select_option') {
    await page
      .locator(step.selector)
      .first()
      .selectOption(step.value, { timeout: remainingMs() })
    attrs.status = 'passed'
    return { event: { name: 'browser_step', attributes: attrs }, passed: true }
  }

  if (step.action === 'click') {
    await page.locator(step.selector).first().click({ timeout: remainingMs() })
    await page.waitForTimeout(50)
    const originViolation = checkOriginSafe()
    if (originViolation) {
      return { gap: { gap_code: 'OFF_ORIGIN_REDIRECT', gap_detail: originViolation } }
    }
    attrs.status = 'passed'
    return { event: { name: 'browser_step', attributes: attrs }, passed: true }
  }

  if (step.action === 'wait_visible') {
    const waitMs = Math.min(Number(step.timeout_ms || remainingMs()), remainingMs())
    try {
      await page.locator(step.selector).first().waitFor({ state: 'visible', timeout: waitMs })
      attrs.status = 'passed'
      return { event: { name: 'browser_step', attributes: attrs }, passed: true }
    } catch {
      attrs.status = 'failed'
      attrs.expected = 'visible'
      attrs.observed = 'not visible before timeout'
      return {
        event: { name: 'browser_step', attributes: attrs },
        passed: false,
        divergent: { step: stepName, expected: 'visible', observed: 'not visible before timeout' },
      }
    }
  }

  if (step.action === 'assert_text') {
    const loc = page.locator(step.selector).first()
    let observed = 'element not found'
    let found = false
    try {
      if ((await loc.count()) > 0 && (await loc.isVisible())) {
        observed = (await loc.innerText({ timeout: Math.min(remainingMs(), 2000) })).trim()
        found = true
      } else if ((await loc.count()) > 0) {
        observed = 'element hidden'
      }
    } catch {
      observed = 'element unreadable'
    }
    if (containsSensitiveMaterial(observed, sensitiveValues)) {
      markSecretSeen()
    }
    const matched = found
      ? step.exact
        ? observed === step.expected.trim()
        : observed.includes(step.expected)
      : false
    const cleanObserved = scrubText(observed, sensitiveValues)
    const cleanExpected = scrubText(step.expected, sensitiveValues)
    attrs.status = matched ? 'passed' : 'failed'
    attrs.expected = cleanExpected
    attrs.observed = cleanObserved
    return {
      event: { name: 'browser_step', attributes: attrs },
      passed: matched,
      divergent: matched
        ? null
        : { step: stepName, expected: cleanExpected, observed: cleanObserved },
    }
  }

  if (step.action === 'assert_url') {
    const originViolation = checkOriginSafe()
    if (originViolation) {
      return { gap: { gap_code: 'OFF_ORIGIN_REDIRECT', gap_detail: originViolation } }
    }
    const observedPath = new URL(page.url()).pathname
    const matched = step.exact
      ? observedPath === step.expected_path
      : observedPath.startsWith(step.expected_path)
    attrs.status = matched ? 'passed' : 'failed'
    attrs.expected = step.expected_path
    attrs.observed = observedPath
    return {
      event: { name: 'browser_step', attributes: attrs },
      passed: matched,
      divergent: matched
        ? null
        : { step: stepName, expected: step.expected_path, observed: observedPath },
    }
  }

  if (step.action === 'assert_state') {
    const loc = page.locator(step.selector).first()
    const count = await loc.count()
    let ok = false
    let observed = 'missing'
    if (step.expected === 'visible') {
      ok = count > 0 && (await loc.isVisible())
      observed = ok ? 'visible' : count > 0 ? 'hidden' : 'missing'
    } else if (step.expected === 'hidden') {
      ok = count === 0 || !(await loc.isVisible())
      observed = ok ? 'hidden' : 'visible'
    } else if (step.expected === 'enabled') {
      ok = count > 0 && (await loc.isEnabled())
      observed = ok ? 'enabled' : count > 0 ? 'disabled' : 'missing'
    } else if (step.expected === 'disabled') {
      ok = count > 0 && (await loc.isDisabled())
      observed = ok ? 'disabled' : count > 0 ? 'enabled' : 'missing'
    } else if (step.expected === 'checked') {
      ok = count > 0 && (await loc.isChecked())
      observed = ok ? 'checked' : count > 0 ? 'unchecked' : 'missing'
    } else if (step.expected === 'unchecked') {
      ok = count > 0 && !(await loc.isChecked())
      observed = ok ? 'unchecked' : count > 0 ? 'checked' : 'missing'
    }
    attrs.status = ok ? 'passed' : 'failed'
    attrs.expected = step.expected
    attrs.observed = observed
    return {
      event: { name: 'browser_step', attributes: attrs },
      passed: ok,
      divergent: ok ? null : { step: stepName, expected: step.expected, observed },
    }
  }

  if (step.action === 'screenshot') {
    onExplicitScreenshot()
    await captureSafeScreenshot(step.name)
    attrs.status = 'passed'
    return { event: { name: 'browser_step', attributes: attrs }, passed: true }
  }

  return {
    gap: {
      gap_code: 'REFUSED',
      gap_detail: `unsupported browser step action: ${step.action}`,
    },
  }
}
