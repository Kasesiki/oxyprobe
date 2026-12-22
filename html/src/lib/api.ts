export type TargetKind = "http" | "tcp"
export type TargetState = "pending" | "up" | "down"
export type ChildState = "pending" | "ok" | "error"

export interface TargetStatus {
  id: string
  name: string
  kind: TargetKind
  status: TargetState
  latency_ms: number | null
  latency_samples_ms: number[]
  last_checked_at: number | null
  consecutive_failures: number
  timeout_ms: number
  last_error: string | null
}

export interface PublicTarget {
  id: string
  name: string
  kind: TargetKind
  status: TargetState
  latency_ms: number | null
  last_checked_at: number | null
}

export interface NodeInfo {
  id: string
  name: string
  kind: "local" | "child"
  status: ChildState
  probe_name: string | null
  last_attempt_at: number | null
  last_success_at: number | null
  last_error: string | null
  generated_at: number | null
}

export interface HistoryPoint {
  at: number
  /** A failure is represented by `null`; there is no redundant `ok` flag. */
  latency_ms: number | null
  /** Failed samples folded into this aggregated point; omitted when zero. */
  failures?: number
}

export interface HistorySummary {
  total: number
  success: number
  sla: number | null
  avg_ms: number | null
  min_ms: number | null
  max_ms: number | null
}

export interface SourceSeries {
  node_id: string
  node_name: string
  stale: boolean
  target: PublicTarget
  last_error: string | null
  summary: HistorySummary
  history: HistoryPoint[]
}

export interface TargetGroup {
  name: string
  kind: TargetKind
  sources: SourceSeries[]
}

export interface HistoryData {
  generated_at: number
  nodes: NodeInfo[]
  targets: TargetGroup[]
}

export interface AdminTargetView extends TargetStatus {
  destination: string
  url: string | null
  host: string | null
  port: number | null
  interval_secs: number
  check_status: boolean
  expected_status: string
}

export interface AdminChildView {
  id: string
  name: string
  raw_url: string
  has_password: boolean
  status: ChildState
  last_attempt_at: number | null
  last_success_at: number | null
  last_error: string | null
  probe_name: string | null
  generated_at: number | null
  target_count: number
}

export interface AdminStateView {
  probe_name: string
  bind: string
  http_port: number
  https_port: number
  https_enabled: boolean
  hsts: boolean
  hsts_max_age_secs: number
  raw_requires_auth: boolean
  probe_interval_secs: number
  child_poll_interval_secs: number
  timeout_ms: number
  targets: AdminTargetView[]
  children: AdminChildView[]
}

export class ApiError extends Error {
  readonly status: number

  constructor(status: number, message: string) {
    super(message)
    this.name = "ApiError"
    this.status = status
  }
}

export function isAbortError(error: unknown): boolean {
  return error instanceof DOMException && error.name === "AbortError"
}

export function errorMessage(error: unknown): string {
  if (error instanceof ApiError) return error.message
  if (error instanceof Error && error.message) return error.message
  return "请求失败"
}

interface ApiRequest {
  method?: "GET" | "POST"
  body?: unknown
  signal?: AbortSignal
}

export async function api<T>(
  path: string,
  options: ApiRequest = {}
): Promise<T> {
  const { method = "GET", body, signal } = options
  const headers = new Headers({ Accept: "application/json" })
  const init: RequestInit = {
    method,
    headers,
    credentials: "same-origin",
    cache: "no-store",
  }
  if (signal) init.signal = signal
  if (body !== undefined) {
    headers.set("Content-Type", "application/json")
    init.body = JSON.stringify(body)
  }

  let response: Response
  try {
    response = await fetch(path, init)
  } catch (error) {
    if (isAbortError(error)) throw error
    throw new ApiError(0, "无法连接到探针服务")
  }

  const text = await response.text()
  let payload: unknown = null
  if (text.length > 0) {
    try {
      payload = JSON.parse(text) as unknown
    } catch {
      payload = null
    }
  }

  if (!response.ok) {
    let message = `请求失败（HTTP ${response.status}）`
    if (typeof payload === "object" && payload !== null && "error" in payload) {
      const apiError = (payload as { error?: unknown }).error
      if (typeof apiError === "string" && apiError.length > 0) {
        message = apiError
      }
    }
    throw new ApiError(response.status, message)
  }
  return payload as T
}

/** The server aggregates each source into at most this many buckets; the
 * chart then downsamples further to fit the actual plot width. Summaries
 * (SLA/avg/min/max) are always computed from the full range server-side. */
const HISTORY_DISPLAY_POINTS = 240

export function fetchHistory(
  rangeSecs: number,
  signal?: AbortSignal
): Promise<HistoryData> {
  const since = Math.floor(Date.now() / 1000) - rangeSecs
  const params = new URLSearchParams({
    since: String(since),
    points: String(HISTORY_DISPLAY_POINTS),
  })
  return api<HistoryData>(`/api/history?${params.toString()}`, { signal })
}

export function fetchAdminState(
  signal?: AbortSignal
): Promise<AdminStateView> {
  return api<AdminStateView>("/api/admin/state", { signal })
}

export function loginAdmin(password: string): Promise<{ ok: boolean }> {
  return api<{ ok: boolean }>("/api/admin/login", {
    method: "POST",
    body: { password },
  })
}

export function logoutAdmin(): Promise<{ ok: boolean }> {
  return api<{ ok: boolean }>("/api/admin/logout", {
    method: "POST",
    body: {},
  })
}
