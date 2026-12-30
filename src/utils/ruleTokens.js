import { domainsOf } from './format.js'

export const DEFAULT_CN_DNS = '223.5.5.5\n119.29.29.29'
export const DEFAULT_OVERSEAS_DNS = 'https://dns.google/dns-query'

export const RULE_KIND_OPTIONS = [
  { id: 'suffix', label: '*.后缀', placeholder: '例如 google.com 或 https://mail.google.com' },
  { id: 'wildcard', label: '*泛域名*', placeholder: '例如 openai 或 cdn-*.example.com' },
  { id: 'prefix', label: '前缀.*', placeholder: '例如 api.internal' },
  { id: 'exact', label: '精确', placeholder: '例如 exact.example.com' },
  { id: 'cidr', label: 'IP/CIDR', placeholder: '例如 10.10.0.0/16 或 10.10.1.5' },
  { id: 'port', label: 'port:端口', placeholder: '例如 22 或 8000-9000' },
  { id: 'proc', label: 'proc:进程', placeholder: '例如 ssh.exe（支持粘贴完整路径）' },
]

export function dnsLinesOf(raw) {
  return [...new Set(String(raw || '').split(/[\s,;]+/).map(s => s.trim()).filter(Boolean))]
}

export function detectRuleKind(rule) {
  const s = String(rule || '').trim()
  if (/^(?:proc|process):/i.test(s)) return { kind: 'proc', badge: '进程', value: s.replace(/^(?:proc|process):/i, '') }
  if (/^port:/i.test(s)) return { kind: 'port', badge: '端口', value: s.replace(/^port:/i, '') }
  if (/^\d{1,3}(\.\d{1,3}){3}(\/\d{1,2})?$/.test(s) || (s.includes(':') && /^[0-9a-f:]+(\/\d{1,3})?$/i.test(s))) {
    return { kind: 'cidr', badge: 'IP', value: s }
  }
  if (s.startsWith('*.') && !s.slice(2).includes('*')) return { kind: 'suffix', badge: '后缀', value: s.slice(2) }
  if (s.startsWith('*') && s.endsWith('*') && s.length > 2) return { kind: 'wildcard', badge: '泛域', value: s.slice(1, -1) }
  if (s.endsWith('.*') && !s.slice(0, -2).includes('*')) return { kind: 'prefix', badge: '前缀', value: s.slice(0, -2) }
  if (s.includes('*') || s.includes('?')) return { kind: 'wildcard', badge: '通配', value: s }
  return { kind: 'exact', badge: '精确', value: s }
}

export function extractHostToken(raw) {
  let s = String(raw || '').trim()
  if (!s) return ''
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(s)) {
    try {
      s = new URL(s).hostname
    } catch {
      s = s.replace(/^[a-z][a-z0-9+.-]*:\/\//i, '').split(/[/?#]/)[0]
    }
  } else {
    s = s.split(/[/?#]/)[0]
  }
  if (!s.includes(':') || s.split(':').length === 2) {
    s = s.replace(/:\d+$/, '')
  }
  return s.trim().toLowerCase()
}

export function buildRuleToken(raw, kind) {
  const s = String(raw || '').trim()
  if (!s) return ''
  if (kind === 'proc') {
    const cleaned = s.replace(/^(?:proc|process):/i, '').replace(/^["']|["']$/g, '').trim()
    const exe = cleaned.split(/[\\/]/).pop()?.trim()
    return exe ? `proc:${exe}` : ''
  }
  if (kind === 'port') {
    const expr = s.replace(/^port:/i, '').trim()
    const range = expr.match(/^(\d{1,5})-(\d{1,5})$/)
    if (range) {
      const a = Number(range[1])
      const b = Number(range[2])
      return a >= 1 && b <= 65535 && a <= b ? `port:${a}-${b}` : ''
    }
    if (/^\d{1,5}$/.test(expr)) {
      const p = Number(expr)
      return p >= 1 && p <= 65535 ? `port:${p}` : ''
    }
    return ''
  }
  if (kind === 'cidr') {
    return s.replace(/^\.+/, '').trim()
  }
  const host = extractHostToken(s)
  if (!host) return ''
  if (kind === 'suffix') {
    const clean = host.replace(/^\*+\.?/, '').replace(/^\.+/, '')
    return clean ? `*.${clean}` : ''
  }
  if (kind === 'wildcard') {
    const clean = host.replace(/^\.+/, '')
    if (!clean) return ''
    return /[*?]/.test(clean) ? clean : `*${clean}*`
  }
  if (kind === 'prefix') {
    const clean = host.replace(/\.?\*+$/, '').replace(/^\.+/, '')
    return clean ? `${clean}.*` : ''
  }
  return host.replace(/^\.+/, '')
}

export function suggestRuleForHost(host = '') {
  const cleaned = String(host || '').trim().replace(/^\[|\]$/g, '').toLowerCase()
  if (!cleaned) return ''
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(cleaned) || cleaned.includes(':')) {
    return cleaned
  }
  const parts = cleaned.split('.').filter(Boolean)
  if (parts.length >= 2) {
    const twoPartTlds = new Set(['co.uk', 'com.cn', 'net.cn', 'org.cn', 'gov.cn', 'com.hk', 'com.tw', 'co.jp'])
    const tail2 = parts.slice(-2).join('.')
    if (parts.length >= 3 && twoPartTlds.has(tail2)) {
      return `*.${parts.slice(-3).join('.')}`
    }
    return `*.${tail2}`
  }
  return cleaned
}

export function extractWireGuardEndpoint(confText) {
  const match = String(confText || '').match(/^\s*Endpoint\s*=\s*([^\r\n#;]+)/im)
  return match ? match[1].trim() : ''
}

export function normalizeUpstreamAddress(raw, protocol = 'http') {
  let s = String(raw || '').trim()
  if (!s) return ''
  if (protocol === 'http' || protocol === 'socks5') {
    s = s.replace(/^(?:https?|socks5?h?):\/\//i, '').split(/[/?#]/)[0].trim()
  }
  return s
}

export function isValidHostPort(raw) {
  const trimmed = String(raw || '').trim()
  const idx = trimmed.lastIndexOf(':')
  if (idx <= 0 || idx === trimmed.length - 1) return false
  const host = trimmed.slice(0, idx).trim().replace(/^\[|\]$/g, '')
  const portStr = trimmed.slice(idx + 1).trim()
  if (!host || /\s/.test(host) || !/^\d{1,5}$/.test(portStr)) return false
  const port = Number(portStr)
  return port >= 1 && port <= 65535
}

export function validateUpstreamDraft(item) {
  if (!item || !item.name?.trim()) {
    return { ok: false, message: '请输入出口名称' }
  }
  if (item.protocol === 'wireguard') {
    const conf = String(item.wireguardConf || '').trim()
    if (!conf) return { ok: false, message: '请粘贴或导入 WireGuard 配置' }
    if (!/^\s*PrivateKey\s*=\s*\S+/im.test(conf)) return { ok: false, message: 'WireGuard 配置缺少 PrivateKey' }
    if (!/^\s*Address\s*=\s*\S+/im.test(conf)) return { ok: false, message: 'WireGuard 配置缺少 Address' }
    if (!/^\s*PublicKey\s*=\s*\S+/im.test(conf)) return { ok: false, message: 'WireGuard 配置缺少 PublicKey' }
    const endpoint = extractWireGuardEndpoint(conf)
    if (!endpoint || !isValidHostPort(endpoint)) {
      return { ok: false, message: 'WireGuard 配置缺少有效的 Endpoint（主机:端口）' }
    }
    return { ok: true, message: '' }
  }
  if (item.protocol === 'interface') {
    if (!item.address?.trim()) return { ok: false, message: '请输入或选择本机网卡名称' }
    return { ok: true, message: '' }
  }
  const normalized = normalizeUpstreamAddress(item.address, item.protocol)
  if (!isValidHostPort(normalized)) {
    return { ok: false, message: '地址格式需为 主机:端口（例如 127.0.0.1:7890）' }
  }
  return { ok: true, message: '' }
}

export function normalizeRuleList(text) {
  return [...new Set(domainsOf(text))]
}
