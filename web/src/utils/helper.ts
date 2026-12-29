import { formatDate } from '@/utils/dateFormat'

/** 字节单位常量 */
const BYTE_UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'] as const
const LAST_BYTE_UNIT = BYTE_UNITS.at(-1)

/** 时间单位配置（秒为单位） */
const TIME_UNITS = [
  { value: 86400, label: '天' },
  { value: 3600, label: '小时' },
  { value: 60, label: '分钟' },
  { value: 1, label: '秒' },
] as const

/** 运行时间格式化精度类型 */
export type UptimeFormat = 'day' | 'hour' | 'minute' | 'second'

/** 字节格式化精度配置 */
export interface ByteDecimalsConfig {
  B?: number
  KB?: number
  MB?: number
  GB?: number
  TB?: number
}

/** 默认字节精度配置 */
const DEFAULT_BYTE_DECIMALS: Required<ByteDecimalsConfig> = {
  B: 0,
  KB: 0,
  MB: 1,
  GB: 1,
  TB: 2,
}

function clampByteUnitIndex(bytes: number): number {
  return Math.max(0, Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), BYTE_UNITS.length - 1))
}

/**
 * 格式化字节数为可读单位
 */
export function formatBytes(bytes: number, decimals = 1): string {
  if (!Number.isFinite(bytes) || bytes <= 0)
    return '0 B'

  const k = 1024
  const i = clampByteUnitIndex(bytes)
  const unit = BYTE_UNITS[i] ?? LAST_BYTE_UNIT
  return `${(bytes / k ** i).toFixed(decimals)} ${unit}`
}

/** 流量额度使用 1024 进制的简短单位；不改变已用量等通用字节格式。 */
export function formatTrafficQuota(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0)
    return '0B'

  const index = clampByteUnitIndex(bytes)
  const value = Number((bytes / 1024 ** index).toFixed(2))
  const unit = index === 0
    ? 'B'
    : (BYTE_UNITS[index] ?? 'PB').replace('B', '')
  return `${value}${unit}`
}

/**
 * 格式化字节数为可读单位（支持自定义精度配置）
 */
export function formatBytesWithConfig(bytes: number, config?: ByteDecimalsConfig): string {
  const { value, unit } = formatBytesSplit(bytes, config)
  return `${value} ${unit}`
}

/**
 * 格式化字节数为分离的数值和单位（支持自定义精度配置）
 */
export function formatBytesSplit(bytes: number, config?: ByteDecimalsConfig): { value: string, unit: string } {
  if (!Number.isFinite(bytes) || bytes <= 0)
    return { value: '0', unit: 'B' }

  const mergedConfig = {
    ...DEFAULT_BYTE_DECIMALS,
    ...config,
  }

  const k = 1024
  const i = clampByteUnitIndex(bytes)
  const unitKey = BYTE_UNITS[i]
  const decimals = (unitKey === 'TB' || unitKey === 'PB')
    ? mergedConfig.TB
    : mergedConfig[unitKey as keyof ByteDecimalsConfig]
  const unit = BYTE_UNITS[i] ?? LAST_BYTE_UNIT
  return {
    value: (bytes / k ** i).toFixed(decimals),
    unit: `${unit}`,
  }
}

/**
 * 格式化字节速率为分离的数值和单位（支持自定义精度配置）
 */
export function formatBytesPerSecondSplit(bytes: number, config?: ByteDecimalsConfig): { value: string, unit: string } {
  const result = formatBytesSplit(bytes, config)
  return { value: result.value, unit: `${result.unit}/s` }
}

/**
 * 格式化字节速率为可读单位（支持自定义精度配置）
 */
export function formatBytesPerSecondWithConfig(bytes: number, config?: ByteDecimalsConfig): string {
  return `${formatBytesWithConfig(bytes, config)}/s`
}

/**
 * 格式化运行时间（支持自定义精度）
 */
export function formatUptimeWithFormat(seconds: number, format: UptimeFormat = 'hour'): string {
  if (!seconds || seconds <= 0)
    return '0 秒'

  const formatMaxUnitIndexMap: Record<UptimeFormat, number> = {
    day: 0,
    hour: 1,
    minute: 2,
    second: 3,
  }

  const maxUnitIndex = formatMaxUnitIndexMap[format]
  const parts: string[] = []
  let remaining = seconds

  for (let i = 0; i < TIME_UNITS.length; i++) {
    const unit = TIME_UNITS[i]
    if (!unit)
      continue
    const { value, label } = unit
    const amount = Math.floor(remaining / value)
    if (amount > 0) {
      parts.push(`${amount} ${label}`)
      remaining %= value
    }
    if (i >= maxUnitIndex) {
      break
    }
  }

  if (parts.length === 0) {
    const fallbackUnit = TIME_UNITS[maxUnitIndex]
    const fallbackLabel = fallbackUnit?.label ?? '秒'
    return `不足 1 ${fallbackLabel}`
  }

  return parts.join(' ')
}

/** 状态阈值配置 */
const STATUS_THRESHOLDS = {
  success: 60,
  warning: 80,
} as const

/**
 * 根据占用百分比返回状态
 */
export function getStatus(percentage: number): 'success' | 'warning' | 'error' {
  if (percentage < STATUS_THRESHOLDS.success)
    return 'success'
  if (percentage < STATUS_THRESHOLDS.warning)
    return 'warning'
  return 'error'
}

/**
 * 格式化时间戳为可读日期时间
 */
export function formatDateTime(timestamp: string | Date | undefined, format = 'YYYY-MM-DD HH:mm:ss'): string {
  if (!timestamp)
    return '-'

  return formatDate(timestamp, format) || '-'
}
