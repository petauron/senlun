import type { IpClassification, IpClassificationSource, IpClassificationType } from '@/utils/rpc'
import { parseTags } from '@/utils/tagHelper'

export const nodeBadgeClass = 'inline-flex min-h-6 shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-full border px-2 py-1 text-[10px] font-bold leading-none tabular-nums shadow-sm'

export const nodeBadgeTones = {
  unknown: {
    tone: 'border-border/70 bg-muted/70 text-muted-foreground',
  },
  poor: {
    tone: 'border-zinc-400/35 bg-zinc-100 text-zinc-600 dark:border-zinc-500/40 dark:bg-zinc-800/70 dark:text-zinc-400',
  },
  common: {
    tone: 'border-zinc-300/70 bg-white text-zinc-800 dark:border-zinc-400/45 dark:bg-zinc-700/45 dark:text-zinc-100',
  },
  uncommon: {
    tone: 'border-green-500/40 bg-green-50 text-green-800 shadow-green-400/15 dark:bg-green-950/65 dark:text-green-300',
  },
  rare: {
    tone: 'border-blue-500/40 bg-blue-50 text-blue-800 shadow-blue-400/15 dark:bg-blue-950/65 dark:text-blue-300',
  },
  epic: {
    tone: 'border-purple-500/45 bg-purple-50 text-purple-800 shadow-purple-400/20 dark:bg-purple-950/65 dark:text-purple-300',
  },
  legendary: {
    tone: 'border-orange-500/50 bg-linear-to-br from-orange-50 to-orange-100 text-orange-900 shadow-orange-400/25 dark:from-orange-950 dark:to-orange-900/65 dark:text-orange-300',
  },
} as const

// Colors sampled from the network-quality reference, shared by route and IP badges.
const qualityGreen = 'border-[#228d5a]/50 bg-[#0d2817] text-[#04b84c]'
const qualityAmber = 'border-[#ca8f3e]/50 bg-[#302416] text-[#ca8f3e]'

export function getIpScoreGrade(score: number | null) {
  if (score === null || !Number.isFinite(score) || score < 0 || score > 100) {
    return {
      label: '待检测',
      tone: nodeBadgeTones.unknown.tone,
    }
  }
  if (score >= 80) {
    return {
      label: score >= 95
        ? '极度纯净'
        : '纯净',
      tone: qualityGreen,
    }
  }
  if (score >= 50) {
    return {
      label: '良好',
      tone: qualityAmber,
    }
  }
  if (score >= 25) {
    return {
      label: '中性',
      tone: qualityAmber,
    }
  }
  return {
    label: '可疑',
    tone: 'border-transparent bg-[#fce4ec] text-[#c62828] dark:bg-[#2d1416] dark:text-[#f85149]',
  }
}

const IP_CLASSIFICATION_DEFAULTS: Record<IpClassificationType, { label: string, shortLabel: string }> = {
  native: { label: '原生 IP', shortLabel: '原生' },
  broadcast: { label: '广播 IP', shortLabel: '广播' },
  anycast: { label: '任播 IP', shortLabel: '任播' },
  unknown: { label: '未知', shortLabel: '' },
}

const IP_CLASSIFICATION_TONES: Record<Exclude<IpClassificationType, 'unknown'>, string> = {
  native: 'border-emerald-500/45 bg-emerald-50 text-emerald-700 dark:border-[#2ea068]/60 dark:bg-[#123622] dark:text-[#34d374]',
  broadcast: 'border-amber-500/45 bg-amber-50 text-amber-800 dark:border-[#ca8f3e]/60 dark:bg-[#382918] dark:text-[#e0a84c]',
  anycast: 'border-blue-500/45 bg-blue-50 text-blue-700 dark:border-[#5796e6]/55 dark:bg-[#10243e] dark:text-[#60a5fa]',
}

function normalizeCountryCode(value: unknown): string | null {
  if (typeof value !== 'string')
    return null
  const trimmed = value.trim().toUpperCase()
  return /^[A-Z]{2}$/.test(trimmed)
    ? trimmed
    : null
}

function isIpClassificationType(value: unknown): value is IpClassificationType {
  return value === 'native' || value === 'broadcast' || value === 'anycast' || value === 'unknown'
}

function isIpClassificationSource(value: unknown): value is IpClassificationSource {
  return value === 'provider_verdict' || value === 'country_comparison' || value === 'unavailable'
}

export function normalizeIpClassification(value: unknown): IpClassification | null {
  if (!value || typeof value !== 'object')
    return null
  const record = value as Record<string, unknown>
  if (!isIpClassificationType(record.type))
    return null
  const rawLabel = typeof record.label === 'string'
    ? record.label.trim()
    : ''
  const label = rawLabel && rawLabel.length <= 64
    ? rawLabel
    : IP_CLASSIFICATION_DEFAULTS[record.type].label
  const source: IpClassificationSource = isIpClassificationSource(record.source)
    ? record.source
    : 'unavailable'
  return {
    type: record.type,
    label,
    geolocated_country_code: normalizeCountryCode(record.geolocated_country_code),
    registered_country_code: normalizeCountryCode(record.registered_country_code),
    source,
  }
}

export interface IpClassificationDisplay {
  known: boolean
  type: IpClassificationType | null
  shortLabel: string
  label: string
  detail: string
  tone: string
}

export function getIpClassificationDisplay(
  classification: IpClassification | null | undefined,
  hasChecked = false,
): IpClassificationDisplay {
  const normalized = normalizeIpClassification(classification)
  if (!normalized) {
    return {
      known: false,
      type: null,
      shortLabel: '',
      label: hasChecked
        ? '未知'
        : '尚未检测',
      detail: '',
      tone: nodeBadgeTones.unknown.tone,
    }
  }

  const geo = normalized.geolocated_country_code
  const reg = normalized.registered_country_code

  if (normalized.type === 'unknown') {
    const detail = geo && !reg
      ? `定位 ${geo} · 注册地未知`
      : '资料不足'
    return {
      known: false,
      type: 'unknown',
      shortLabel: '',
      label: IP_CLASSIFICATION_DEFAULTS.unknown.label,
      detail,
      tone: nodeBadgeTones.unknown.tone,
    }
  }

  const detail = reg && geo
    ? `注册 ${reg} · 定位 ${geo}`
    : geo
      ? `定位 ${geo}`
      : reg
        ? `注册 ${reg}`
        : normalized.source === 'provider_verdict'
          ? 'Net.Coffee 判定'
          : ''

  return {
    known: true,
    type: normalized.type,
    shortLabel: IP_CLASSIFICATION_DEFAULTS[normalized.type].shortLabel,
    label: IP_CLASSIFICATION_DEFAULTS[normalized.type].label,
    detail,
    tone: IP_CLASSIFICATION_TONES[normalized.type],
  }
}

function parseBandwidthTag(text: string) {
  const match = /^(?:带宽\s*)?(\d+(?:\.\d+)?)\s*([KMG])(?:bps|bit\/s|口)?$/i.exec(text.trim())
  if (!match)
    return null
  const amount = Number(match[1])
  const unit = match[2]!.toUpperCase()
  const megabits = amount * (unit === 'G'
    ? 1000
    : unit === 'K'
      ? 0.001
      : 1)
  if (!Number.isFinite(megabits) || megabits <= 0)
    return null
  let tone = 'text-muted-foreground'
  if (megabits >= 2500)
    tone = 'text-orange-700 dark:text-[#FF8000]'
  else if (megabits >= 1000)
    tone = 'text-purple-700 dark:text-[#BC6AFF]'
  else if (megabits >= 300)
    tone = 'text-blue-700 dark:text-[#409CFF]'
  else if (megabits >= 100)
    tone = 'text-success'
  return { text: String(amount) + unit, megabits, tone }
}

export function getBandwidthBadge(tags: string | undefined) {
  for (const tag of parseTags(tags)) {
    const bandwidth = parseBandwidthTag(tag.text)
    if (bandwidth)
      return bandwidth
  }
  return null
}

export function getNodeDisplayTags(tags: string | undefined) {
  return parseTags(tags).filter(tag => !parseBandwidthTag(tag.text))
}

export function getReturnRouteGrade(label: string) {
  if (!label.trim() || /未知|未识别|unknown/i.test(label))
    return null
  // These are detected route families, not an inference from latency or speed.
  if (/CN2[-\s]*GIA|CTG[-\s]*GIA|\bGIA\b|\b9929\b|\bCU2\b|\bCMIN2\b/i.test(label)) {
    return {
      label: '顶级优化',
      premium: true,
      tone: qualityGreen,
      cardTone: qualityGreen,
    }
  }
  if (/\b(?:CN2|CN2GT|10099)\b/i.test(label)) {
    return {
      label: '一般优化',
      premium: false,
      tone: qualityAmber,
      cardTone: 'border-[#326aa4] bg-[#102e50] text-[#58aaff]',
    }
  }
  return {
    label: '普通线路',
    premium: false,
    tone: qualityAmber,
    cardTone: 'border-[#535353] bg-[#292929] text-[#b4b4b4]',
  }
}
