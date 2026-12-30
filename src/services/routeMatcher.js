import { domainsOf } from '../utils/format.js'

export function exitNameFor(target, upstreams = []) {
  if (target === 'system') return 'Windows 选路'
  if (target === 'wlan') return 'WLAN 直连'
  if (target === 'reject') return '拒绝连接'
  const upstream = upstreams.find(item => item.id === target)
  return upstream ? (upstream.name?.trim() || '未命名上游') : '未命名出口'
}

function compilePattern(pattern) {
  if (pattern.startsWith('*.')) {
    const suffix = pattern.slice(2)
    if (suffix && !suffix.includes('*') && !suffix.includes('?')) {
      return { kind: 'suffix', value: suffix }
    }
  }
  if (pattern.includes('*') || pattern.includes('?')) {
    const escaped = pattern
      .replace(/[.+^${}()|[\]\\]/g, '\\$&')
      .replace(/\*/g, '.*')
      .replace(/\?/g, '.')
    return { kind: 'wildcard', regex: new RegExp(`^${escaped}$`) }
  }
  return { kind: 'exact', value: pattern }
}

function matchesRule(clean, matcher) {
  if (matcher.kind === 'exact') return clean === matcher.value
  if (matcher.kind === 'suffix') return clean === matcher.value || clean.endsWith(`.${matcher.value}`)
  return matcher.regex.test(clean)
}

function parseIpv4ToUint(ip) {
  const parts = ip.split('.')
  if (parts.length !== 4) return null
  let value = 0
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return null
    const n = Number(part)
    if (n < 0 || n > 255) return null
    value = ((value << 8) | n) >>> 0
  }
  return value
}

function parseCidrRule(pattern) {
  const [rawIp, rawPrefix] = pattern.split('/')
  const ip = (rawIp || '').trim().toLowerCase()
  if (!ip) return null
  const v4 = parseIpv4ToUint(ip)
  if (v4 !== null) {
    const prefix = rawPrefix === undefined ? 32 : Number(rawPrefix)
    if (!Number.isInteger(prefix) || prefix < 0 || prefix > 32) return null
    const mask = prefix === 0 ? 0 : (0xffffffff << (32 - prefix)) >>> 0
    return {
      family: 4,
      normalized: `${ip}/${prefix}`,
      net: (v4 & mask) >>> 0,
      mask,
    }
  }
  if (ip.includes(':') && /^[0-9a-f:]+$/i.test(ip)) {
    const prefix = rawPrefix === undefined ? 128 : Number(rawPrefix)
    if (!Number.isInteger(prefix) || prefix < 0 || prefix > 128) return null
    return {
      family: 6,
      normalized: `${ip}/${prefix}`,
      ip,
      prefix,
    }
  }
  return null
}

function parsePortRule(pattern) {
  const expr = pattern.slice('port:'.length).trim()
  const range = expr.match(/^(\d{1,5})-(\d{1,5})$/)
  if (range) {
    const start = Number(range[1])
    const end = Number(range[2])
    if (start >= 1 && end <= 65535 && start <= end) {
      return { start, end, expr: `${start}-${end}` }
    }
    return null
  }
  if (/^\d{1,5}$/.test(expr)) {
    const p = Number(expr)
    if (p >= 1 && p <= 65535) return { start: p, end: p, expr: String(p) }
  }
  return null
}

function extractTypedRulePayload(rawStr, ruleType = '') {
  const match = rawStr.match(/^(ProcessName|DstPort|IPCIDR6?|GeoIP|DomainSuffix|DomainWildcard|Domain)(?:\((.*)\)|\/(.*))$/)
  if (match) {
    return {
      type: match[1],
      value: (match[2] ?? match[3] ?? '').trim(),
    }
  }
  return {
    type: ruleType || '',
    value: rawStr,
  }
}

export function buildRouteLookup(rules) {
  const outboundToExit = new Map([
    ['DIRECT', { exitId: 'system', exitName: 'Windows 选路' }],
    ['PhysicalDirect', { exitId: 'wlan', exitName: 'WLAN 直连' }],
    ['REJECT', { exitId: 'reject', exitName: '拒绝连接' }],
  ])
  for (const upstream of rules.upstreams || []) {
    outboundToExit.set(`upstream_${upstream.id}`, {
      exitId: upstream.id,
      exitName: exitNameFor(upstream.id, rules.upstreams),
    })
  }

  const exactMap = new Map()
  const suffixMap = new Map()
  const wildcards = []
  const processMap = new Map()
  const portRules = []
  const cidrRules = []
  const seen = new Set()
  const activeRules = []
  const activeExits = new Map()
  let nextOrder = 0

  for (const group of rules.groups || []) {
    if (group.enabled === false) continue
    const ruleName = group.name?.trim() || '未命名规则组'
    activeRules.push([group.id, ruleName])
    const exitName = exitNameFor(group.target, rules.upstreams)
    activeExits.set(group.target, exitName)

    for (const raw of domainsOf(group.domains)) {
      const pattern = raw.replace(/^\.+/, '').toLowerCase()
      if (!pattern || seen.has(pattern)) continue
      seen.add(pattern)
      const meta = {
        order: nextOrder++,
        ruleId: group.id,
        ruleName,
        exitId: group.target,
        exitName,
      }

      if (pattern.startsWith('proc:') || pattern.startsWith('process:')) {
        const proc = pattern.replace(/^(?:proc|process):/, '').trim()
        if (proc && !processMap.has(proc)) processMap.set(proc, meta)
        continue
      }
      if (pattern.startsWith('port:')) {
        const parsed = parsePortRule(pattern)
        if (parsed) portRules.push({ ...meta, ...parsed })
        continue
      }
      const cidr = parseCidrRule(pattern)
      if (cidr) {
        cidrRules.push({ ...meta, ...cidr })
        continue
      }

      const matcher = compilePattern(pattern)
      if (matcher.kind === 'exact') {
        if (!exactMap.has(matcher.value)) exactMap.set(matcher.value, meta)
      } else if (matcher.kind === 'suffix') {
        if (!suffixMap.has(matcher.value)) suffixMap.set(matcher.value, meta)
      } else {
        wildcards.push({ ...meta, matcher })
      }
    }
  }

  const cnFallbackExitId = rules.cnFallback || 'wlan'
  const fallbackExitId = rules.fallback || 'system'
  const fallbackExitName = exitNameFor(fallbackExitId, rules.upstreams)
  if (cnFallbackExitId !== fallbackExitId) {
    activeRules.push(['geoip-cn', 'GeoIP 国内直连'])
    activeExits.set(cnFallbackExitId, exitNameFor(cnFallbackExitId, rules.upstreams))
  }
  activeRules.push(['unmatched', '未匹配'])
  activeExits.set(fallbackExitId, fallbackExitName)

  function lookupDomainMeta(clean) {
    let best = exactMap.get(clean) || null

    if (suffixMap.size > 0) {
      let candidate = clean
      while (candidate) {
        const hit = suffixMap.get(candidate)
        if (hit && (!best || hit.order < best.order)) {
          best = hit
        }
        const dot = candidate.indexOf('.')
        if (dot < 0) break
        candidate = candidate.slice(dot + 1)
      }
    }

    for (const item of wildcards) {
      if (best && item.order >= best.order) break
      if (matchesRule(clean, item.matcher)) {
        best = item
        break
      }
    }

    return best
  }

  function lookupPortMeta(rawPort) {
    const expr = String(rawPort || '').trim()
    if (!expr) return null
    const exactRange = portRules.find(item => item.expr === expr)
    if (exactRange) return exactRange
    const portNum = Number(expr)
    if (Number.isInteger(portNum) && portNum >= 1 && portNum <= 65535) {
      return portRules.find(item => portNum >= item.start && portNum <= item.end) || null
    }
    return null
  }

  function lookupCidrMeta(rawIpOrCidr) {
    const cleaned = String(rawIpOrCidr || '').trim().toLowerCase().replace(/^\[|\]$/g, '')
    if (!cleaned) return null
    const normalizedHit = cidrRules.find(item => item.normalized === cleaned)
    if (normalizedHit) return normalizedHit
    const bareIp = cleaned.split('/')[0]
    const v4 = parseIpv4ToUint(bareIp)
    if (v4 !== null) {
      return cidrRules.find(item => item.family === 4 && ((v4 & item.mask) >>> 0) === item.net) || null
    }
    return cidrRules.find(item => item.family === 6 && item.ip === bareIp) || null
  }

  function isUserProcessRule(procName = '') {
    const cleaned = String(procName || '').trim().toLowerCase()
    return Boolean(cleaned && processMap.has(cleaned))
  }

  function toResult(meta) {
    return {
      ruleId: meta.ruleId,
      ruleName: meta.ruleName,
      exitId: meta.exitId,
      exitName: meta.exitName,
    }
  }

  function resolve(hostOrPayload = '', outboundHint = '', ruleType = '') {
    const rawStr = String(hostOrPayload).trim()
    const typed = extractTypedRulePayload(rawStr, ruleType)

    if (typed.type === 'GeoIP') {
      const exit = (outboundHint && outboundToExit.get(outboundHint)) || {
        exitId: cnFallbackExitId,
        exitName: exitNameFor(cnFallbackExitId, rules.upstreams),
      }
      return {
        ruleId: 'geoip-cn',
        ruleName: 'GeoIP 国内直连',
        exitId: exit.exitId,
        exitName: exit.exitName,
      }
    }

    if (typed.type === 'ProcessName') {
      const meta = processMap.get(typed.value.toLowerCase())
      if (meta) return toResult(meta)
    }

    if (typed.type === 'DstPort') {
      const meta = lookupPortMeta(typed.value)
      if (meta) return toResult(meta)
    }

    if (typed.type === 'IPCIDR' || typed.type === 'IPCIDR6') {
      const meta = lookupCidrMeta(typed.value)
      if (meta) return toResult(meta)
    }

    const clean = typed.value
      .replace(/^\[([^\]]+)\](?::\d+)?$/, '$1')
      .replace(/:\d+$/, '')
      .toLowerCase()

    if (clean) {
      const domainMeta = lookupDomainMeta(clean)
      if (domainMeta) return toResult(domainMeta)
      const cidrMeta = lookupCidrMeta(clean)
      if (cidrMeta) return toResult(cidrMeta)
    }

    if (outboundHint && outboundToExit.has(outboundHint)) {
      const { exitId, exitName } = outboundToExit.get(outboundHint)
      return {
        ruleId: 'unmatched',
        ruleName: '未匹配',
        exitId,
        exitName,
      }
    }

    return {
      ruleId: 'unmatched',
      ruleName: '未匹配',
      exitId: fallbackExitId,
      exitName: fallbackExitName,
    }
  }

  return {
    activeRules,
    activeExits: Array.from(activeExits.entries()),
    fallbackExitId,
    fallbackExitName,
    isUserProcessRule,
    resolve,
  }
}

export function parseMihomoLogPayload(msg = '', lookup) {
  const trimmed = msg.trim()
  if (!trimmed.startsWith('[TCP]') && !trimmed.startsWith('[UDP]')) return null
  if (trimmed.includes('apex -->')) return null

  const dialPrefix = trimmed.startsWith('[TCP] dial ')
    ? '[TCP] dial '
    : trimmed.startsWith('[UDP] dial ')
      ? '[UDP] dial '
      : null

  if (dialPrefix) {
    const dialRest = trimmed.slice(dialPrefix.length)
    const outbound = dialRest.split(/\s+/)[0] || ''
    const arrowPos = dialRest.indexOf('--> ')
    if (arrowPos < 0) return null
    const afterArrow = dialRest.slice(arrowPos + 4)
    const [targetAddr, errRaw = '连接失败'] = afterArrow.split(' error: ')
    const lastColon = targetAddr.lastIndexOf(':')
    const host = (lastColon > 0 ? targetAddr.slice(0, lastColon) : targetAddr).trim()

    let matchPayload = host
    const matchIdx = dialRest.indexOf('(match ')
    if (matchIdx >= 0) {
      matchPayload = dialRest.slice(matchIdx + 7).split(')')[0] || host
    }

    const typedMatch = extractTypedRulePayload(matchPayload)
    if (typedMatch.type === 'ProcessName' && !lookup.isUserProcessRule(typedMatch.value)) {
      return null
    }

    const { ruleId, ruleName, exitId, exitName } = lookup.resolve(
      matchPayload.startsWith('Match') ? host : matchPayload,
      outbound,
    )

    const reason = errRaw.includes('i/o timeout') || errRaw.includes('timed out')
      ? '连接超时'
      : errRaw.includes('refused') || errRaw.includes('connectex')
        ? '连接被拒绝'
        : '连接失败'

    return {
      timestamp: Date.now(),
      host,
      rule: ruleName,
      exit: exitName,
      failed: true,
      reason,
      ruleId,
      exitId,
    }
  }

  const arrowPos = trimmed.indexOf('--> ')
  if (arrowPos < 0) return null
  const afterArrow = trimmed.slice(arrowPos + 4)
  const matchSplit = afterArrow.split(' match ')
  if (matchSplit.length < 2) return null
  const [targetAddr, matchPart] = matchSplit
  const lastColon = targetAddr.lastIndexOf(':')
  const host = (lastColon > 0 ? targetAddr.slice(0, lastColon) : targetAddr).trim()
  const [ruleExpr, rawOutbound = ''] = matchPart.split(' using ')
  const outbound = rawOutbound.trim()

  const typedExpr = extractTypedRulePayload(ruleExpr.trim())
  if (typedExpr.type === 'ProcessName' && !lookup.isUserProcessRule(typedExpr.value)) {
    return null
  }

  const { ruleId, ruleName, exitId, exitName } = lookup.resolve(
    ruleExpr.startsWith('Match') ? host : ruleExpr,
    outbound,
  )

  const failed = outbound === 'REJECT' || exitId === 'reject'
  const reason = failed
    ? (ruleId === 'unmatched' ? '默认规则拒绝' : '命中拒绝规则')
    : ''

  return {
    timestamp: Date.now(),
    host,
    rule: ruleName,
    exit: exitName,
    failed,
    reason,
    ruleId,
    exitId,
  }
}
