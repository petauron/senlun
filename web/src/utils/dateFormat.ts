const DATE_ONLY_PATTERN = /^(\d{4})-(\d{2})-(\d{2})$/
const FORMAT_TOKEN_PATTERN = /YYYY|MM|M|DD|D|HH|mm|ss/g

function pad2(value: number): string {
  return String(value).padStart(2, '0')
}

export function toValidDate(input: string | number | Date | undefined): Date | null {
  if (input === undefined || input === '')
    return null
  if (typeof input === 'string') {
    const match = DATE_ONLY_PATTERN.exec(input)
    if (match)
      return new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3]))
  }
  const date = input instanceof Date
    ? new Date(input.getTime())
    : new Date(input)
  return Number.isNaN(date.getTime())
    ? null
    : date
}

export function formatDate(
  input: string | number | Date | undefined,
  format = 'YYYY-MM-DD HH:mm:ss',
): string {
  const date = toValidDate(input)
  if (!date)
    return ''
  const tokens: Record<string, string> = {
    YYYY: String(date.getFullYear()),
    MM: pad2(date.getMonth() + 1),
    M: String(date.getMonth() + 1),
    DD: pad2(date.getDate()),
    D: String(date.getDate()),
    HH: pad2(date.getHours()),
    mm: pad2(date.getMinutes()),
    ss: pad2(date.getSeconds()),
  }
  return format.replace(FORMAT_TOKEN_PATTERN, token => tokens[token] ?? token)
}
