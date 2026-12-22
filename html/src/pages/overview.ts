import {
  errorMessage,
  fetchHistory,
  isAbortError,
  type HistoryData,
  type SourceSeries,
  type TargetGroup,
  type TargetState,
} from "@/lib/api"
import { ChartView, type ChartSeries } from "@/lib/chart"
import {
  byId,
  cloneTemplate,
  query,
  setClass,
  setHidden,
  setText,
} from "@/lib/dom"
import {
  TARGET_STATE_LABELS,
  formatLatencyCompact,
  formatPercent,
  formatRelative,
  formatTime,
} from "@/lib/format"
import { startVisiblePolling } from "@/lib/use-visible-interval"

const RANGES = [3_600, 21_600, 86_400, 604_800, 2_592_000, 7_776_000, 31_536_000]

function groupStatus(group: TargetGroup): TargetState {
  const states = group.sources.map((source) => source.target.status)
  if (states.includes("down")) return "down"
  if (states.length > 0 && states.every((state) => state === "pending")) return "pending"
  return "up"
}

interface MergedSummary {
  sla: number | null
  avg: number | null
  min: number | null
  max: number | null
}

function summaryOf(sources: SourceSeries[]): MergedSummary {
  let total = 0
  let success = 0
  let weightedAvg = 0
  let avgWeight = 0
  let min: number | null = null
  let max: number | null = null
  for (const source of sources) {
    const summary = source.summary
    total += summary.total
    success += summary.success
    if (summary.avg_ms !== null && summary.success > 0) {
      weightedAvg += summary.avg_ms * summary.success
      avgWeight += summary.success
    }
    if (summary.min_ms !== null) min = min === null ? summary.min_ms : Math.min(min, summary.min_ms)
    if (summary.max_ms !== null) max = max === null ? summary.max_ms : Math.max(max, summary.max_ms)
  }
  return {
    sla: total > 0 ? (success / total) * 100 : null,
    avg: avgWeight > 0 ? weightedAvg / avgWeight : null,
    min,
    max,
  }
}

interface LegendEntry {
  root: HTMLElement
  line: HTMLElement
  name: HTMLElement
  stale: HTMLElement
}

interface ErrorEntry {
  root: HTMLElement
  name: HTMLElement
  message: HTMLElement
}

class TargetCard {
  readonly root: HTMLElement
  private readonly name: HTMLElement
  private readonly kind: HTMLElement
  private readonly status: HTMLElement
  private readonly checked: HTMLElement
  private readonly stats: Record<"sla" | "avg" | "min" | "max", HTMLElement>
  private readonly legendBox: HTMLElement
  private readonly errorsBox: HTMLElement
  private readonly chart: ChartView
  private readonly legend = new Map<string, LegendEntry>()
  private readonly errorRows = new Map<string, ErrorEntry>()
  private lastRender: {
    sources: SourceSeries[]
    nodeColors: Map<string, number>
    windowStart: number
    windowEnd: number
    rangeSecs: number
  } | null = null

  constructor() {
    this.root = cloneTemplate<HTMLElement>("target-card-template")
    this.name = query(this.root, "[data-field='name']")
    this.kind = query(this.root, "[data-field='kind']")
    this.status = query(this.root, "[data-field='status']")
    this.checked = query(this.root, "[data-field='checked']")
    this.stats = {
      sla: query(this.root, "[data-stat='sla']"),
      avg: query(this.root, "[data-stat='avg']"),
      min: query(this.root, "[data-stat='min']"),
      max: query(this.root, "[data-stat='max']"),
    }
    this.legendBox = query(this.root, "[data-field='legend']")
    this.errorsBox = query(this.root, "[data-field='errors']")
    this.chart = new ChartView(query(this.root, "[data-field='chart']"))
  }

  update(
    group: TargetGroup,
    nodeColors: Map<string, number>,
    windowStart: number,
    windowEnd: number,
    rangeSecs: number
  ): void {
    const status = groupStatus(group)
    const lastChecked = group.sources.reduce<number | null>((latest, source) => {
      const value = source.target.last_checked_at
      if (value === null) return latest
      return latest === null ? value : Math.max(latest, value)
    }, null)

    setText(this.name, group.name)
    setText(this.kind, group.kind.toUpperCase())
    setClass(this.status, `badge tone-${status}`)
    setText(this.status, TARGET_STATE_LABELS[status] ?? status)
    setText(
      this.checked,
      lastChecked ? `上次探测 ${formatRelative(lastChecked)}` : "尚未探测"
    )
    this.checked.title = lastChecked ? formatTime(lastChecked, true) : ""

    const stats = summaryOf(group.sources)
    setText(this.stats.sla, stats.sla === null ? "—" : formatPercent(stats.sla))
    setText(this.stats.avg, stats.avg === null ? "—" : formatLatencyCompact(stats.avg))
    setText(this.stats.min, stats.min === null ? "—" : formatLatencyCompact(stats.min))
    setText(this.stats.max, stats.max === null ? "—" : formatLatencyCompact(stats.max))

    this.syncLegend(group.sources, nodeColors)
    this.syncErrors(group.sources)

    this.lastRender = { sources: group.sources, nodeColors, windowStart, windowEnd, rangeSecs }
    this.drawChart()
  }

  redraw(): void {
    this.drawChart()
  }

  private drawChart(): void {
    const current = this.lastRender
    if (!current) return
    const series: ChartSeries[] = current.sources.map((source) => ({
      nodeId: source.node_id,
      nodeName: source.node_name,
      colorIndex: current.nodeColors.get(source.node_id) ?? 1,
      points: source.history,
    }))
    this.chart.render(series, current.windowStart, current.windowEnd, current.rangeSecs)
  }

  private syncLegend(sources: SourceSeries[], nodeColors: Map<string, number>): void {
    const active = new Set<string>()
    for (const source of sources) {
      active.add(source.node_id)
      const colorIndex = nodeColors.get(source.node_id) ?? 1
      let entry = this.legend.get(source.node_id)
      if (!entry) {
        const root = cloneTemplate<HTMLElement>("legend-item-template")
        entry = {
          root,
          line: query(root, ".legend-line"),
          name: query(root, "[data-legend-name]"),
          stale: query(root, "[data-legend-stale]"),
        }
        this.legend.set(source.node_id, entry)
        this.legendBox.appendChild(root)
      }
      setClass(entry.line, `legend-line series-${colorIndex}`)
      setText(entry.name, source.node_name)
      entry.root.title = source.node_name
      setHidden(entry.stale, !source.stale)
    }
    for (const [nodeId, entry] of this.legend) {
      if (!active.has(nodeId)) {
        entry.root.remove()
        this.legend.delete(nodeId)
      }
    }
  }

  private syncErrors(sources: SourceSeries[]): void {
    const active = new Set<string>()
    for (const source of sources) {
      if (!source.last_error) continue
      active.add(source.node_id)
      let entry = this.errorRows.get(source.node_id)
      if (!entry) {
        const root = cloneTemplate<HTMLElement>("node-error-template")
        entry = {
          root,
          name: query(root, "[data-node-error-name]"),
          message: query(root, "[data-node-error-message]"),
        }
        this.errorRows.set(source.node_id, entry)
        this.errorsBox.appendChild(root)
      }
      setText(entry.name, `${source.node_name}: `)
      setText(entry.message, source.last_error)
      entry.root.title = source.last_error
    }
    for (const [nodeId, entry] of this.errorRows) {
      if (!active.has(nodeId)) {
        entry.root.remove()
        this.errorRows.delete(nodeId)
      }
    }
  }
}

interface NodeErrorRow {
  root: HTMLElement
  name: HTMLElement
  message: HTMLElement
}

export function mountOverview(): void {
  document.title = "OxyProbe · 总览"

  let rangeSecs = 86_400
  try {
    const saved = Number(window.localStorage.getItem("oxyprobe-range"))
    if (RANGES.includes(saved)) rangeSecs = saved
  } catch {
    // Ignore storage failures (private mode).
  }

  const rangeSelect = byId<HTMLSelectElement>("range-select")
  rangeSelect.value = String(rangeSecs)
  const refreshButton = byId<HTMLButtonElement>("overview-refresh")
  const refreshIcon = query<SVGElement>(refreshButton, "svg")
  const updatedLabel = byId("overview-updated")
  const errorBox = byId("overview-error")
  const errorTitle = byId("overview-error-title")
  const errorMessageBox = byId("overview-error-message")
  const skeleton = byId("overview-skeleton")
  const dataView = byId("overview-data")
  const nodeErrors = byId("node-errors")
  const targetList = byId("target-list")
  const targetEmpty = byId("target-empty")

  const targetCards = new Map<string, TargetCard>()
  const nodeErrorRows = new Map<string, NodeErrorRow>()

  let data: HistoryData | null = null
  let error: string | null = null
  let refreshing = false
  let requestSeq = 0
  let controller: AbortController | null = null

  const setRefreshing = (value: boolean) => {
    refreshing = value
    refreshButton.disabled = value
    refreshIcon.classList.toggle("animate-spin", value)
  }

  const setError = (title: string, message: string | null) => {
    setText(errorTitle, title)
    setText(errorMessageBox, message ?? "")
    setHidden(errorBox, !message)
  }

  const syncNodeErrors = (next: HistoryData) => {
    const childErrors = next.nodes.filter(
      (node) => node.kind === "child" && node.status === "error"
    )
    const active = new Set<string>()
    for (const node of childErrors) {
      active.add(node.id)
      let row = nodeErrorRows.get(node.id)
      if (!row) {
        const root = cloneTemplate<HTMLElement>("node-error-template")
        row = {
          root,
          name: query(root, "[data-node-error-name]"),
          message: query(root, "[data-node-error-message]"),
        }
        nodeErrorRows.set(node.id, row)
        nodeErrors.appendChild(root)
      }
      setText(row.name, `节点 ${node.name} 不可达：`)
      setText(row.message, node.last_error ?? "请求失败")
    }
    for (const [id, row] of nodeErrorRows) {
      if (!active.has(id)) {
        row.root.remove()
        nodeErrorRows.delete(id)
      }
    }
  }

  const renderTargets = () => {
    if (!data) return
    const windowEnd = data.generated_at || Math.floor(Date.now() / 1000)
    const windowStart = windowEnd - rangeSecs
    const nodeColors = new Map<string, number>()
    data.nodes.forEach((node, index) => nodeColors.set(node.id, (index % 10) + 1))

    setText(byId("summary-probes"), String(data.nodes.length))
    setText(
      byId("summary-probes-hint"),
      data.nodes.length <= 1 ? "仅本机" : `本机 + ${data.nodes.length - 1} 个子探针`
    )

    const statuses = data.targets.map(groupStatus)
    const online = statuses.filter((status) => status === "up").length
    const down = statuses.filter((status) => status === "down").length
    const childErrors = data.nodes.filter(
      (node) => node.kind === "child" && node.status === "error"
    )
    const attention = down + childErrors.length

    setText(byId("summary-targets"), String(data.targets.length))
    setText(
      byId("summary-targets-hint"),
      data.targets.length === 0 ? "尚未添加" : "按目标合并各节点"
    )
    setText(byId("summary-online"), String(online))
    setText(
      byId("summary-online-hint"),
      data.targets.length === 0 ? "暂无目标" : `${online} / ${data.targets.length}`
    )
    setText(byId("summary-attention"), String(attention))
    setText(
      byId("summary-attention-hint"),
      attention === 0
        ? "全部正常"
        : `异常 ${down}${childErrors.length > 0 ? ` · 子探针 ${childErrors.length}` : ""}`
    )

    syncNodeErrors(data)

    setHidden(targetEmpty, data.targets.length > 0)
    setHidden(targetList, data.targets.length === 0)

    const activeKeys = new Set<string>()
    for (const group of data.targets) {
      const key = `${group.kind}\u0000${group.name}`
      activeKeys.add(key)
      let card = targetCards.get(key)
      if (!card) {
        card = new TargetCard()
        targetCards.set(key, card)
        targetList.appendChild(card.root)
      }
      card.update(group, nodeColors, windowStart, windowEnd, rangeSecs)
    }
    for (const [key, card] of targetCards) {
      if (!activeKeys.has(key)) {
        card.root.remove()
        targetCards.delete(key)
      }
    }
  }

  const render = () => {
    setHidden(skeleton, data !== null)
    setHidden(dataView, data === null)
    if (!data) {
      setError("无法加载探针状态", error)
      return
    }
    setError("刷新失败", error)
    setText(updatedLabel, `更新于 ${formatRelative(data.generated_at)}`)
    renderTargets()
  }

  async function load(manual = false): Promise<void> {
    const seq = ++requestSeq
    controller?.abort()
    const current = new AbortController()
    controller = current
    if (manual) setRefreshing(true)
    try {
      const next = await fetchHistory(rangeSecs, current.signal)
      if (seq !== requestSeq) return
      data = next
      error = null
      render()
    } catch (caught) {
      if (isAbortError(caught) || seq !== requestSeq) return
      error = errorMessage(caught)
      render()
    } finally {
      if (manual && seq === requestSeq) setRefreshing(false)
    }
  }

  refreshButton.addEventListener("click", () => void load(true))
  byId("overview-retry").addEventListener("click", () => void load(true))
  rangeSelect.addEventListener("change", () => {
    rangeSecs = Number(rangeSelect.value)
    if (!RANGES.includes(rangeSecs)) rangeSecs = 86_400
    try {
      window.localStorage.setItem("oxyprobe-range", String(rangeSecs))
    } catch {
      // Ignore storage failures.
    }
    void load(true)
  })

  let resizeTimer = 0
  window.addEventListener("resize", () => {
    window.clearTimeout(resizeTimer)
    resizeTimer = window.setTimeout(() => {
      if (!data) return
      for (const card of targetCards.values()) card.redraw()
    }, 160)
  })

  startVisiblePolling(() => {
    if (!refreshing) void load(false)
  }, 15_000)

  void load(false)
}
