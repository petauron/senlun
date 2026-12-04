import { toValidDate } from '@/utils/dateFormat'
import { CURRENCY_SYMBOLS, normalizeCurrency } from '@/utils/financeHelper'

/** 计费周期类型 */
export type BillingCycleType = 'monthly' | 'quarterly' | 'semi_annual' | 'annual' | 'biennial' | 'triennial' | 'quinquennial' | 'once' | 'custom'

/** 过期状态类型 */
export type ExpireStatus = 'expired' | 'critical' | 'warning' | 'normal' | 'long_term'

/** 支持的标签颜色 */
export type TagColor
  = | 'ruby'
    | 'gray'
    | 'gold'
    | 'bronze'
    | 'brown'
    | 'yellow'
    | 'amber'
    | 'orange'
    | 'tomato'
    | 'red'
    | 'crimson'
    | 'pink'
    | 'plum'
    | 'purple'
    | 'violet'
    | 'iris'
    | 'indigo'
    | 'blue'
    | 'cyan'
    | 'teal'
    | 'jade'
    | 'green'
    | 'grass'
    | 'lime'
    | 'mint'
    | 'sky'

/** 所有支持的标签颜色列表 */
export const TAG_COLORS = [
  'ruby',
  'gray',
  'gold',
  'bronze',
  'brown',
  'yellow',
  'amber',
  'orange',
  'tomato',
  'red',
  'crimson',
  'pink',
  'plum',
  'purple',
  'violet',
  'iris',
  'indigo',
  'blue',
  'cyan',
  'teal',
  'jade',
  'green',
  'grass',
  'lime',
  'mint',
  'sky',
] as const

/** 计费周期范围配置（天） */
const BILLING_CYCLE_RANGES: Array<{ type: BillingCycleType, min: number, max: number }> = [
  { type: 'monthly', min: 27, max: 32 },
  { type: 'quarterly', min: 87, max: 95 },
  { type: 'semi_annual', min: 175, max: 185 },
  { type: 'annual', min: 360, max: 370 },
  { type: 'biennial', min: 720, max: 750 },
  { type: 'triennial', min: 1080, max: 1150 },
  { type: 'quinquennial', min: 1800, max: 1850 },
]

/** 过期状态阈值配置（天） */
const EXPIRE_THRESHOLDS = {
  critical: 7, // 7天内过期显示红色
  warning: 15, // 15天内过期显示橙色
  long_term: 36500, // 约100年视为长期
} as const

const TAG_COLOR_SUFFIX_REGEX = /<(\w+)>$/
const TAG_COLOR_SUFFIX_REMOVE_REGEX = /<\w+>$/

/**
 * 解析计费周期类型
 * @param billingCycle 计费周期（天）
 * @returns 计费周期类型
 */
export function parseBillingCycleType(billingCycle: number): BillingCycleType {
  if (billingCycle === -1)
    return 'once'

  for (const range of BILLING_CYCLE_RANGES) {
    if (billingCycle >= range.min && billingCycle <= range.max) {
      return range.type
    }
  }

  return 'custom'
}

/**
 * 获取计费周期的显示文本
 * @param billingCycle 计费周期（天）
 * @returns 显示文本
 */
export function getBillingCycleText(billingCycle: number): string {
  const type = parseBillingCycleType(billingCycle)

  const texts: Record<BillingCycleType, string> = {
    monthly: '月',
    quarterly: '季',
    semi_annual: '半年',
    annual: '年',
    biennial: '两年',
    triennial: '三年',
    quinquennial: '五年',
    once: '一次性',
    custom: `${billingCycle} 天`,
  }

  return texts[type]
}

const DAY_MS = 86_400_000

/**
 * 判断两个日期是否处于同一本地日历日
 */
export function isSameLocalCalendarDay(a: Date, b: Date): boolean {
  return a.getFullYear() === b.getFullYear()
    && a.getMonth() === b.getMonth()
    && a.getDate() === b.getDate()
}

/**
 * 判断过期时间戳是否已到达或超过当前时间
 * @param expiredMs 过期时间戳（毫秒）
 * @param nowMs 当前时间戳（毫秒）
 * @returns 是否已过期
 */
export function isExpiredTimestamp(expiredMs: number, nowMs = Date.now()): boolean {
  return expiredMs <= nowMs
}

/**
 * 计算距离过期的天数
 * @param expiredAt 过期时间（字符串或时间戳）
 * @param nowMs 当前时间戳（毫秒）
 * @returns 距离过期的天数，负数表示已过期
 */
export function getDaysUntilExpired(expiredAt: string | number | undefined, nowMs = Date.now()): number {
  if (!expiredAt)
    return 0

  const expiredDate = toValidDate(expiredAt)
  if (!expiredDate)
    return 0

  const diffMs = expiredDate.getTime() - nowMs
  const nowDate = new Date(nowMs)

  if (diffMs <= 0) {
    if (isSameLocalCalendarDay(nowDate, expiredDate))
      return 0
    return -Math.max(1, Math.floor(Math.abs(diffMs) / DAY_MS))
  }

  if (isSameLocalCalendarDay(nowDate, expiredDate))
    return 0
  return Math.max(1, Math.ceil(diffMs / DAY_MS))
}

/**
 * 获取过期状态
 * @param expiredAt 过期时间
 * @param nowMs 当前时间戳（毫秒）
 * @returns 过期状态
 */
export function getExpireStatus(expiredAt: string | number | undefined, nowMs = Date.now()): ExpireStatus {
  const expiredDate = toValidDate(expiredAt)
  if (!expiredDate || isExpiredTimestamp(expiredDate.getTime(), nowMs))
    return 'expired'

  const days = getDaysUntilExpired(expiredAt, nowMs)
  if (days < EXPIRE_THRESHOLDS.critical)
    return 'critical'
  if (days < EXPIRE_THRESHOLDS.warning)
    return 'warning'
  if (days > EXPIRE_THRESHOLDS.long_term)
    return 'long_term'
  return 'normal'
}

/**
 * 获取过期时间的文本颜色类
 * @param expiredAt 过期时间
 * @param nowMs 当前时间戳（毫秒）
 * @returns Tailwind 文本颜色类
 */
export function getExpireTextClass(expiredAt: string | number | undefined, nowMs = Date.now()): string {
  const status = getExpireStatus(expiredAt, nowMs)

  if (status === 'expired' || status === 'critical')
    return 'text-destructive'
  if (status === 'warning')
    return 'text-yellow-600 dark:text-yellow-400'
  if (status === 'long_term')
    return 'text-muted-foreground'
  return '' // text-emerald-600 dark:text-emerald-400
}

/**
 * 获取过期时间的显示文本
 * @param expiredAt 过期时间
 * @param nowMs 当前时间戳（毫秒）
 * @returns 显示文本
 */
export function getExpireText(expiredAt: string | number | undefined, nowMs = Date.now()): string {
  const days = getDaysUntilExpired(expiredAt, nowMs)
  const status = getExpireStatus(expiredAt, nowMs)

  if (status === 'expired')
    return '已过期'
  if (status === 'long_term')
    return '长期'
  if (days <= 0)
    return '今日到期'
  return `${days} 天`
}

/**
 * 解析带颜色的标签
 * @param tag 标签字符串，支持格式 "文本<颜色>"
 * @returns 解析后的标签对象
 */
export function parseTagWithColor(tag: string): { text: string, color: TagColor | null } {
  const colorMatch = tag.match(TAG_COLOR_SUFFIX_REGEX)
  if (colorMatch && colorMatch[1]) {
    const colorCandidate = colorMatch[1].toLowerCase()
    const text = tag.replace(TAG_COLOR_SUFFIX_REMOVE_REGEX, '')
    if ((TAG_COLORS as readonly string[]).includes(colorCandidate)) {
      return { text, color: colorCandidate as TagColor }
    }
  }
  return { text: tag, color: null }
}

/**
 * 解析标签字符串为标签列表
 * @param tags 标签字符串，用分号分隔
 * @returns 标签数组
 */
export function parseTags(tags: string | undefined): Array<{ text: string, color: TagColor }> {
  if (!tags || tags.trim() === '')
    return []

  const tagList = tags.split(';')
    .map(tag => parseTagWithColor(tag.trim()))
    .map(({ text, color }) => ({
      text: text.trim(),
      color,
    }))
    .filter(({ text }) => text !== '')

  const defaultColors: readonly TagColor[] = [
    'gray',
    'green',
    'blue',
    'violet',
    'amber',
  ]

  return tagList.map(({ text, color }, index) => {
    const defaultColor = defaultColors[index % defaultColors.length] ?? 'gray'
    return {
      text,
      color: color ?? defaultColor,
    }
  })
}

/**
 * 格式化价格显示
 * @param price 价格
 * @param currency 货币代码或符号
 * @returns 价格显示文本
 */
export function formatPrice(price: number, currency: string = 'CNY'): string {
  if (price === 0 || price === -1)
    return '免费'
  const code = normalizeCurrency(currency)
  const symbol = CURRENCY_SYMBOLS[code]
  return `${symbol}${price}`
}

/**
 * 格式化价格和计费周期
 * @param price 价格
 * @param billingCycle 计费周期（天）
 * @param currency 货币代码或符号
 * @returns 完整的价格显示文本
 */
export function formatPriceWithCycle(
  price: number,
  billingCycle: number,
  currency: string = 'CNY',
): string {
  const priceText = formatPrice(price, currency)
  const cycleText = getBillingCycleText(billingCycle)
  return price > 0
    ? `${priceText}/${cycleText}`
    : priceText
}
