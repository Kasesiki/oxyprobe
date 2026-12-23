import type { HistoryPoint } from "./api"
import { cloneTemplate, query } from "./dom"
import {
  formatAxisLatency,
  formatAxisTime,
  formatLatency,
  formatTime,
} from "./format"

export interface ChartSeries {
  nodeId: string
  nodeName: string
  colorIndex: number
  points: HistoryPoint[]
}

const SVG_NS = "http://www.w3.org/2000/svg"
const HEIGHT = 220
const MAX_CHART_POINTS = 160
const MIN_CHART_POINTS = 32

interface PixelPoint {
  x: number
  y: number
}

interface RenderState {
  series: ChartSeries[]
  windowStart: number
  windowEnd: number
  rangeSecs: number
  left: number
  top: number
  plotWidth: number
  plotHeight: number
  width: number
  xStart: number
  xEnd: number
  prepared: PreparedSource[]
}

interface PreparedSource extends ChartSeries {
  displayPoints: HistoryPoint[]
  colorIndex: number
}

function niceTicks(min: number, max: number, intervals = 4): number[] {
  let lo = min
  let hi = max
  if (!Number.isFinite(lo) || !Number.isFinite(hi)) return [0, 1]
  if (hi <= lo) {
    const delta = Math.max(Math.abs(lo) * 0.1, 1)
    lo = Math.max(0, lo - delta)
    hi += delta
  }
  const rawStep = (hi - lo) / intervals
  const magnitude = 10 ** Math.floor(Math.log10(rawStep))
  const normalized = rawStep / magnitude
  const factor =
    normalized <= 1 ? 1 : normalized <= 2 ? 2 : normalized <= 2.5 ? 2.5 : normalized <= 5 ? 5 : 10
  const step = factor * magnitude
  const start = Math.floor(lo / step) * step
  const end = Math.ceil(hi / step) * step
  const ticks: number[] = []
  for (let value = start, guard = 0; value <= end + step * 0.25 && guard < 32; value += step, guard++) {
    ticks.push(Number(value.toFixed(6)))
  }
  return ticks.length >= 2 ? ticks : [lo, hi]
}

/** Monotone cubic interpolation in pixel space (smooth, never overshoots). */
function smoothPath(points: PixelPoint[]): string {
  const count = points.length
  if (count === 0) return ""
  if (count === 1) return `M ${points[0].x} ${points[0].y} l 0.01 0`
  if (count === 2) {
    return `M ${points[0].x} ${points[0].y} L ${points[1].x} ${points[1].y}`
  }
  const h: number[] = []
  const delta: number[] = []
  for (let i = 0; i < count - 1; i++) {
    const dx = points[i + 1].x - points[i].x
    const dy = points[i + 1].y - points[i].y
    h.push(dx)
    delta.push(dx === 0 ? 0 : dy / dx)
  }
  const tangent: number[] = new Array<number>(count).fill(0)
  tangent[0] = delta[0]
  tangent[count - 1] = delta[count - 2]
  for (let i = 1; i < count - 1; i++) {
    if (delta[i - 1] * delta[i] <= 0) {
      tangent[i] = 0
    } else {
      tangent[i] = (delta[i - 1] + delta[i]) / 2
      const limit = 3 * Math.min(Math.abs(delta[i - 1]), Math.abs(delta[i]))
      if (Math.abs(tangent[i]) > limit) {
        tangent[i] = Math.sign(tangent[i]) * limit
      }
    }
  }
  let d = `M ${points[0].x} ${points[0].y}`
  for (let i = 0; i < count - 1; i++) {
    const p0 = points[i]
    const p1 = points[i + 1]
    const c1x = p0.x + h[i] / 3
    const c1y = p0.y + (tangent[i] * h[i]) / 3
    const c2x = p1.x - h[i] / 3
    const c2y = p1.y - (tangent[i + 1] * h[i]) / 3
    d += ` C ${c1x} ${c1y}, ${c2x} ${c2y}, ${p1.x} ${p1.y}`
  }
  return d
}

/** Bucket adjacent samples to `maxPoints`; never allocate more DOM for a dense
 * source. Aggregated points fold failure counts so outages stay visible. */
function downsample(points: HistoryPoint[], maxPoints: number): HistoryPoint[] {
  if (points.length <= maxPoints) return points
  const buckets = maxPoints
  const result: HistoryPoint[] = []
  for (let bucket = 0; bucket < buckets; bucket++) {
    const start = Math.floor((bucket * points.length) / buckets)
    const end = Math.floor(((bucket + 1) * points.length) / buckets)
    if (end <= start) continue
    let latencySum = 0
    let successes = 0
    let failures = 0
    let atSum = 0
    for (let i = start; i < end; i++) {
      const point = points[i]
      atSum += point.at
      if (point.latency_ms !== null && Number.isFinite(point.latency_ms)) {
        successes++
        latencySum += point.latency_ms
        failures += point.failures ?? 0
      } else {
        failures += point.failures && point.failures > 0 ? point.failures : 1
      }
    }
    const ok = successes > 0
    const point: HistoryPoint = {
      at: Math.round(atSum / (end - start)),
      ok,
      latency_ms: ok ? latencySum / successes : null,
    }
    if (failures > 0) point.failures = failures
    result.push(point)
  }
  return result
}

function nearestPoint(points: HistoryPoint[], target: number): HistoryPoint | null {
  if (points.length === 0) return null
  if (points.length === 1) return points[0]
  let lo = 0
  let hi = points.length - 1
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1
    if (points[mid].at < target) lo = mid
    else hi = mid
  }
  const left = points[lo]
  const right = points[hi]
  return Math.abs(left.at - target) <= Math.abs(right.at - target) ? left : right
}

interface TooltipRow {
  root: HTMLElement
  name: HTMLElement
  value: HTMLElement
  swatch: HTMLElement
}

/** Native SVG chart bound to a prebuilt DOM subtree from
 * `#target-card-template`; only path `d` attributes and text nodes update on
 * refresh, never the page structure. */
export class ChartView {
  private readonly box: HTMLElement
  private readonly svg: SVGSVGElement
  private readonly gridRows: HTMLElement[]
  private readonly xLabels: SVGTextElement[]
  private readonly linesLayer: SVGGElement
  private readonly failPath: SVGPathElement
  private readonly cursor: SVGLineElement
  private readonly empty: HTMLElement
  private readonly tooltip: HTMLElement
  private readonly tooltipTime: HTMLElement
  private readonly tooltipRows: HTMLElement
  private readonly lines = new Map<string, SVGPathElement>()
  private readonly tooltipRowMap = new Map<string, TooltipRow>()
  private state: RenderState | null = null

  constructor(box: HTMLElement) {
    this.box = box
    this.svg = query<SVGSVGElement>(box, "svg.chart-svg")
    this.gridRows = Array.from(box.querySelectorAll<HTMLElement>("[data-layer='grid'] .chart-grid-row"))
    this.xLabels = Array.from(box.querySelectorAll<SVGTextElement>("[data-layer='x-labels'] text"))
    this.linesLayer = query<SVGGElement>(box, "[data-layer='lines']")
    this.failPath = query<SVGPathElement>(box, ".chart-fail-path")
    this.cursor = query<SVGLineElement>(box, ".chart-cursor")
    this.empty = query<HTMLElement>(box, "[data-field='chart-empty']")
    this.tooltip = query<HTMLElement>(box, "[data-field='tooltip']")
    this.tooltipTime = query<HTMLElement>(this.tooltip, "[data-tooltip-time]")
    this.tooltipRows = query<HTMLElement>(this.tooltip, "[data-tooltip-rows]")
    this.svg.addEventListener("pointerleave", () => this.hideTooltip())
    this.svg.addEventListener("pointermove", (event) => this.onPointerMove(event))
  }

  render(series: ChartSeries[], windowStart: number, windowEnd: number, rangeSecs: number): void {
    const prepared: PreparedSource[] = series.map((source) => ({
      ...source,
      displayPoints: source.points
        .filter((point) => point.at >= windowStart && point.at <= windowEnd)
        .sort((a, b) => a.at - b.at),
    }))

    const successes: number[] = []
    let dataStart = Infinity
    let dataEnd = -Infinity
    for (const source of prepared) {
      for (const point of source.displayPoints) {
        dataStart = Math.min(dataStart, point.at)
        dataEnd = Math.max(dataEnd, point.at)
        if (point.latency_ms !== null && Number.isFinite(point.latency_ms)) {
          successes.push(point.latency_ms)
        }
      }
    }
    if (successes.length === 0 || !Number.isFinite(dataStart)) {
      const hasPoints = dataStart !== Infinity
      this.state = null
      this.svg.hidden = true
      this.tooltip.hidden = true
      this.empty.hidden = false
      this.empty.textContent = hasPoints ? "所选时间范围内暂无成功样本" : "所选时间范围内暂无趋势数据"
      return
    }

    const width = Math.max(this.box.clientWidth, 280)
    const height = HEIGHT
    const left = width < 420 ? 48 : 56
    const right = 14
    const top = 12
    const bottom = 26
    const plotWidth = Math.max(width - left - right, 20)
    const plotHeight = height - top - bottom

    const targetPoints = Math.min(
      MAX_CHART_POINTS,
      Math.max(MIN_CHART_POINTS, Math.floor(plotWidth / 5))
    )
    for (const source of prepared) {
      source.displayPoints = downsample(source.displayPoints, targetPoints)
    }

    // Recompute the visible extent after downsampling so the first and last
    // plotted samples land exactly on the left and right plot edges.
    dataStart = Infinity
    dataEnd = -Infinity
    for (const source of prepared) {
      for (const point of source.displayPoints) {
        dataStart = Math.min(dataStart, point.at)
        dataEnd = Math.max(dataEnd, point.at)
      }
    }
    const dataSpan = dataEnd - dataStart
    let xStart: number
    let xEnd: number
    if (dataSpan < rangeSecs) {
      // The whole probe history is shorter than the selected range: ignore the
      // range limit and spread all samples across the full plot width. A lone
      // sample has no span, so anchor it at the right edge.
      if (dataSpan > 0) {
        xStart = dataStart
        xEnd = dataEnd
      } else {
        xStart = dataEnd - 1
        xEnd = dataEnd
      }
    } else {
      xStart = windowStart
      xEnd = windowEnd
    }
    const domain = xEnd - xStart

    const rawMin = Math.min(...successes)
    const rawMax = Math.max(...successes)
    const pad = Math.max((rawMax - rawMin) * 0.1, rawMax * 0.04, 0.5)
    const ticks = niceTicks(Math.max(0, rawMin - pad), rawMax + pad, 4)
    const yMin = ticks[0]
    const yMax = ticks[ticks.length - 1]

    const xScale = (at: number) =>
      left + Math.min(1, Math.max(0, (at - xStart) / (domain || 1))) * plotWidth
    const yScale = (value: number) =>
      top + (1 - (value - yMin) / (yMax - yMin || 1)) * plotHeight

    this.svg.hidden = false
    this.empty.hidden = true
    this.svg.setAttribute("viewBox", `0 0 ${width} ${height}`)
    this.svg.setAttribute("width", String(width))
    this.svg.setAttribute("height", String(height))

    for (let index = 0; index < this.gridRows.length; index++) {
      const row = this.gridRows[index]
      const tick = ticks[index]
      if (tick === undefined) {
        row.toggleAttribute("hidden", true)
        continue
      }
      row.toggleAttribute("hidden", false)
      const y = yScale(tick)
      const line = query<SVGLineElement>(row, "line")
      const label = query<SVGTextElement>(row, "text")
      line.setAttribute("x1", String(left))
      line.setAttribute("x2", String(left + plotWidth))
      line.setAttribute("y1", String(y))
      line.setAttribute("y2", String(y))
      label.setAttribute("x", String(left - 7))
      label.setAttribute("y", String(y + 3.5))
      label.textContent = formatAxisLatency(tick)
    }

    const tickCount = width < 420 ? 3 : width < 720 ? 4 : 5
    const axisRange = xEnd - xStart
    for (let index = 0; index < this.xLabels.length; index++) {
      const label = this.xLabels[index]
      if (index >= tickCount) {
        label.toggleAttribute("hidden", true)
        continue
      }
      label.toggleAttribute("hidden", false)
      const fraction = tickCount === 1 ? 0.5 : index / (tickCount - 1)
      label.setAttribute("x", String(left + fraction * plotWidth))
      label.setAttribute("y", String(height - 7))
      label.setAttribute(
        "text-anchor",
        index === 0 ? "start" : index === tickCount - 1 ? "end" : "middle"
      )
      label.textContent = formatAxisTime(xStart + fraction * domain, axisRange)
    }

    const activeKeys = new Set(prepared.map((source) => source.nodeId))
    for (const [key, path] of this.lines) {
      if (!activeKeys.has(key)) {
        path.remove()
        this.lines.delete(key)
      }
    }
    for (const [key, row] of this.tooltipRowMap) {
      if (!activeKeys.has(key)) {
        row.root.remove()
        this.tooltipRowMap.delete(key)
      }
    }

    const failSegments: string[] = []
    for (const source of prepared) {
      let path = this.lines.get(source.nodeId)
      if (!path) {
        path = document.createElementNS(SVG_NS, "path")
        this.lines.set(source.nodeId, path)
        this.linesLayer.appendChild(path)
      }
      path.setAttribute("class", `chart-line series-${source.colorIndex}`)

      let segment: PixelPoint[] = []
      const pathParts: string[] = []
      const flush = () => {
        if (segment.length > 0) {
          pathParts.push(smoothPath(segment))
          segment = []
        }
      }
      for (const point of source.displayPoints) {
        const failed = (point.failures ?? 0) > 0 || point.latency_ms === null
        if (failed) {
          const fx = xScale(point.at)
          failSegments.push(`M ${fx - 1.4} ${top + plotHeight} l 2.8 0`)
        }
        if (point.latency_ms === null || !Number.isFinite(point.latency_ms)) {
          flush()
          continue
        }
        segment.push({ x: xScale(point.at), y: yScale(point.latency_ms) })
      }
      flush()
      path.setAttribute("d", pathParts.join(" "))
    }
    this.failPath.setAttribute("d", failSegments.join(" "))

    this.state = {
      series: prepared,
      windowStart,
      windowEnd,
      rangeSecs,
      left,
      top,
      plotWidth,
      plotHeight,
      width,
      xStart,
      xEnd,
      prepared,
    }
    this.hideTooltip()
  }

  private hideTooltip(): void {
    this.tooltip.hidden = true
    this.cursor.setAttribute("visibility", "hidden")
  }

  private onPointerMove(event: PointerEvent): void {
    const state = this.state
    if (!state) return
    const rect = this.svg.getBoundingClientRect()
    if (rect.width === 0) return
    const svgX = ((event.clientX - rect.left) / rect.width) * state.width
    if (svgX < state.left || svgX > state.left + state.plotWidth) {
      this.hideTooltip()
      return
    }
    const xTime =
      state.xStart + ((svgX - state.left) / state.plotWidth) * (state.xEnd - state.xStart)

    let globalPoint: HistoryPoint | null = null
    let globalDistance = Infinity
    for (const source of state.prepared) {
      const point = nearestPoint(source.displayPoints, xTime)
      if (!point) continue
      const distance = Math.abs(point.at - xTime)
      if (distance < globalDistance) {
        globalDistance = distance
        globalPoint = point
      }
    }
    if (!globalPoint) {
      this.hideTooltip()
      return
    }

    const selectedX =
      state.left +
      ((globalPoint.at - state.xStart) / (state.xEnd - state.xStart || 1)) * state.plotWidth
    this.cursor.setAttribute("x1", String(selectedX))
    this.cursor.setAttribute("x2", String(selectedX))
    this.cursor.setAttribute("y1", String(state.top))
    this.cursor.setAttribute("y2", String(state.top + state.plotHeight))
    this.cursor.setAttribute("visibility", "visible")

    this.tooltipTime.textContent = formatTime(globalPoint.at, true)
    for (const source of state.prepared) {
      const row = this.ensureTooltipRow(source)
      row.swatch.setAttribute("class", `chart-swatch series-${source.colorIndex}`)
      row.name.textContent = source.nodeName
      const point = nearestPoint(source.displayPoints, globalPoint.at)
      row.value.className = "mono"
      if (!point) {
        row.value.textContent = "—"
      } else if (point.latency_ms !== null) {
        const failures = point.failures ?? 0
        row.value.textContent =
          failures > 0
            ? `${formatLatency(point.latency_ms)} · 失败 ${failures}`
            : formatLatency(point.latency_ms)
      } else {
        row.value.textContent = point.failures && point.failures > 0 ? `失败 ${point.failures}` : "失败"
        row.value.className = "mono text-destructive"
      }
    }

    this.tooltip.hidden = false
    const tooltipWidth = this.tooltip.offsetWidth
    let leftPos = selectedX + 12
    if (leftPos + tooltipWidth > state.width - 4) leftPos = selectedX - 12 - tooltipWidth
    leftPos = Math.max(4, Math.min(leftPos, state.width - tooltipWidth - 4))
    this.tooltip.style.left = `${leftPos}px`
    this.tooltip.style.top = "4px"
  }

  private ensureTooltipRow(source: PreparedSource): TooltipRow {
    let row = this.tooltipRowMap.get(source.nodeId)
    if (!row) {
      const root = cloneTemplate<HTMLElement>("chart-tooltip-row-template")
      row = {
        root,
        name: query<HTMLElement>(root, "[data-tooltip-name]"),
        value: query<HTMLElement>(root, "[data-tooltip-value]"),
        swatch: query<HTMLElement>(root, ".chart-swatch"),
      }
      this.tooltipRowMap.set(source.nodeId, row)
      this.tooltipRows.appendChild(root)
    }
    return row
  }
}
