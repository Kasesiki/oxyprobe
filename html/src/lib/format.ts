import type { ChildState, TargetState } from "./api"

const TIME_FORMAT = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
})

const TIME_WITH_SECONDS = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hourCycle: "h23",
})

const CLOCK_FORMAT = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
})

const DAY_TIME_FORMAT = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
})

const DAY_FORMAT = new Intl.DateTimeFormat("zh-CN", {
  month: "2-digit",
  day: "2-digit",
})

function safeDate(unixSeconds: number): Date | null {
  if (!Number.isFinite(unixSeconds) || unixSeconds <= 0) return null
  const date = new Date(unixSeconds * 1000)
  return Number.isNaN(date.getTime()) ? null : date
}

export function formatTime(
  unixSeconds: number | null | undefined,
  withSeconds = false
): string {
  if (unixSeconds === null || unixSeconds === undefined) return "—"
  const date = safeDate(unixSeconds)
  if (!date) return "—"
  const formatter = withSeconds ? TIME_WITH_SECONDS : TIME_FORMAT
  return formatter.format(date).replace(/\//g, "-")
}

export function formatAxisTime(unixSeconds: number, rangeSecs: number): string {
  const date = safeDate(unixSeconds)
  if (!date) return ""
  if (rangeSecs <= 86_400) {
    return CLOCK_FORMAT.format(date).replace(/\//g, "-")
  }
  if (rangeSecs <= 7 * 86_400) {
    return DAY_TIME_FORMAT.format(date).replace(/\//g, "-")
  }
  return DAY_FORMAT.format(date).replace(/\//g, "-")
}

export function formatRelative(unixSeconds: number | null | undefined): string {
  if (unixSeconds === null || unixSeconds === undefined) return "—"
  if (!safeDate(unixSeconds)) return "—"
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSeconds)
  if (diff < 5) return "刚刚"
  if (diff < 60) return `${diff * 1000} ms前`
  if (diff < 3_600) return `${Math.floor(diff / 60)} 分钟前`
  if (diff < 86_400) return `${Math.floor(diff / 3_600)} 小时前`
  if (diff < 86_400 * 30) return `${Math.floor(diff / 86_400)} 天前`
  return formatTime(unixSeconds)
}

/** Durations are displayed in milliseconds everywhere in the UI. */
export function formatInterval(seconds: number): string {
  return `${Math.round(seconds * 1_000)} ms`
}

export function formatMs(value: number): string {
  return `${value} ms`
}

export function formatLatency(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) {
    return "—"
  }
  return `${value.toFixed(2)} ms`
}

export function formatLatencyCompact(value: number): string {
  return `${value.toFixed(2)} ms`
}

export function formatAxisLatency(value: number): string {
  if (value === 0) return "0ms"
  const fixed = value >= 100 ? value.toFixed(0) : value >= 10 ? value.toFixed(1) : value.toFixed(2)
  return `${String(Number(fixed))}ms`
}

export function formatPercent(value: number): string {
  if (!Number.isFinite(value)) return "—"
  return `${value.toFixed(value >= 99.995 ? 2 : 3)}%`
}

export function isHttpUrl(value: string): boolean {
  try {
    const url = new URL(value)
    return (
      (url.protocol === "http:" || url.protocol === "https:") &&
      url.hostname.length > 0
    )
  } catch {
    return false
  }
}

export const TARGET_STATE_LABELS: Record<TargetState, string> = {
  pending: "等待探测",
  up: "在线",
  down: "异常",
}

export const CHILD_STATE_LABELS: Record<ChildState, string> = {
  pending: "等待拉取",
  ok: "已连接",
  error: "不可达",
}
