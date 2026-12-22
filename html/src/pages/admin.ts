import { setAdminHeaderActions } from "@/components/header"
import {
  ApiError,
  api,
  errorMessage,
  fetchAdminState,
  loginAdmin,
  logoutAdmin,
  type AdminChildView,
  type AdminStateView,
  type AdminTargetView,
  type TargetKind,
} from "@/lib/api"
import {
  byId,
  cloneTemplate,
  query,
  setClass,
  setHidden,
  setText,
} from "@/lib/dom"
import {
  CHILD_STATE_LABELS,
  TARGET_STATE_LABELS,
  formatInterval,
  formatLatency,
  formatMs,
  formatRelative,
  isHttpUrl,
} from "@/lib/format"
import { confirmDialog, setAlert, toast } from "@/lib/ui"
import { startVisiblePolling } from "@/lib/use-visible-interval"

type AuthState = "checking" | "login" | "authenticated"
type TabId = "targets" | "children" | "settings"

const RANGE_MAX = 86_400
const RANGE_MS_MAX = RANGE_MAX * 1_000
const DEFAULT_EXPECTED_STATUS = "200-399"

function parseInteger(value: string): number | null {
  const trimmed = value.trim()
  if (!/^\d+$/.test(trimmed)) return null
  const parsed = Number(trimmed)
  return Number.isSafeInteger(parsed) ? parsed : null
}

function withBusy(button: HTMLButtonElement, handler: () => Promise<void>): void {
  button.disabled = true
  void handler().finally(() => {
    button.disabled = false
  })
}

function reportAdminError(error: unknown, sessionExpired: () => void): void {
  if (error instanceof ApiError && error.status === 401) {
    sessionExpired()
    return
  }
  toast(errorMessage(error), true)
}

class AdminTargetRow {
  readonly root: HTMLElement
  target: AdminTargetView
  private readonly name: HTMLElement
  private readonly kind: HTMLElement
  private readonly status: HTMLElement
  private readonly destination: HTMLElement
  private readonly latency: HTMLElement
  private readonly interval: HTMLElement
  private readonly timeout: HTMLElement
  private readonly statusCheck: HTMLElement
  private readonly failures: HTMLElement
  private readonly checked: HTMLElement
  private readonly error: HTMLElement

  constructor(
    target: AdminTargetView,
    onEdit: (target: AdminTargetView) => void,
    onDelete: (target: AdminTargetView) => void
  ) {
    this.target = target
    this.root = cloneTemplate<HTMLElement>("admin-target-row-template")
    this.name = query(this.root, "[data-field='name']")
    this.kind = query(this.root, "[data-field='kind']")
    this.status = query(this.root, "[data-field='status']")
    this.destination = query(this.root, "[data-field='destination']")
    this.latency = query(this.root, "[data-field='latency']")
    this.interval = query(this.root, "[data-field='interval']")
    this.timeout = query(this.root, "[data-field='timeout']")
    this.statusCheck = query(this.root, "[data-field='status-check']")
    this.failures = query(this.root, "[data-field='failures']")
    this.checked = query(this.root, "[data-field='checked']")
    this.error = query(this.root, "[data-field='error']")
    query<HTMLButtonElement>(this.root, "[data-action='edit']").addEventListener("click", () =>
      onEdit(this.target)
    )
    query<HTMLButtonElement>(this.root, "[data-action='delete']").addEventListener("click", () =>
      onDelete(this.target)
    )
    this.update(target)
  }

  update(target: AdminTargetView): void {
    this.target = target
    setText(this.name, target.name)
    setText(this.kind, target.kind.toUpperCase())
    setClass(this.status, `badge tone-${target.status}`)
    setText(this.status, TARGET_STATE_LABELS[target.status] ?? target.status)
    setText(this.destination, target.destination)
    this.destination.title = target.destination
    setText(this.latency, formatLatency(target.latency_ms))
    setText(this.interval, formatInterval(target.interval_secs))
    setText(this.timeout, `${target.timeout_ms} ms`)
    setText(
      this.statusCheck,
      target.check_status ? `状态码 ${target.expected_status}` : "不校验状态码"
    )
    setHidden(this.statusCheck, target.kind !== "http")
    setText(this.failures, String(target.consecutive_failures))
    setText(this.checked, `上次探测 ${formatRelative(target.last_checked_at)}`)
    setText(this.error, target.last_error ?? "")
    this.error.title = target.last_error ?? ""
    setHidden(this.error, !target.last_error)
  }
}

class AdminChildRow {
  readonly root: HTMLElement
  child: AdminChildView
  private readonly name: HTMLElement
  private readonly status: HTMLElement
  private readonly lock: HTMLElement
  private readonly rawUrl: HTMLElement
  private readonly targetCount: HTMLElement
  private readonly lastSuccess: HTMLElement
  private readonly probeName: HTMLElement
  private readonly error: HTMLElement

  constructor(child: AdminChildView, onDelete: (child: AdminChildView) => void) {
    this.child = child
    this.root = cloneTemplate<HTMLElement>("admin-child-row-template")
    this.name = query(this.root, "[data-field='name']")
    this.status = query(this.root, "[data-field='status']")
    this.lock = query(this.root, "[data-field='lock']")
    this.rawUrl = query(this.root, "[data-field='raw-url']")
    this.targetCount = query(this.root, "[data-field='target-count']")
    this.lastSuccess = query(this.root, "[data-field='last-success']")
    this.probeName = query(this.root, "[data-field='probe-name']")
    this.error = query(this.root, "[data-field='error']")
    query<HTMLButtonElement>(this.root, "[data-action='delete']").addEventListener("click", () =>
      onDelete(this.child)
    )
    this.update(child)
  }

  update(child: AdminChildView): void {
    this.child = child
    setText(this.name, child.name)
    setClass(this.status, `badge tone-${child.status}`)
    setText(this.status, CHILD_STATE_LABELS[child.status] ?? child.status)
    setHidden(this.lock, !child.has_password)
    setText(this.rawUrl, child.raw_url)
    this.rawUrl.title = child.raw_url
    setText(this.targetCount, String(child.target_count))
    setText(this.lastSuccess, `上次成功 ${formatRelative(child.last_success_at)}`)
    setText(this.probeName, child.probe_name ?? "")
    setHidden(this.probeName, !child.probe_name)
    setText(this.error, child.last_error ?? "")
    this.error.title = child.last_error ?? ""
    setHidden(this.error, !child.last_error)
  }
}

export function mountAdmin(): void {
  document.title = "OxyProbe · 管理"

  let auth: AuthState = "checking"
  let admin: AdminStateView | null = null
  let bannerError: string | null = null
  let currentTab: TabId = "targets"
  let editingTarget: AdminTargetView | null = null
  let requestSeq = 0

  const targetRows = new Map<string, AdminTargetRow>()
  const childRows = new Map<string, AdminChildRow>()

  const views = {
    checking: byId("admin-checking"),
    login: byId("admin-login-view"),
    connectError: byId("admin-connect-error"),
    main: byId("admin-main"),
  }

  const targetDialog = byId<HTMLDialogElement>("target-dialog")
  const targetForm = byId<HTMLFormElement>("target-form")
  const targetDialogTitle = byId("target-dialog-title")
  const targetName = byId<HTMLInputElement>("target-name")
  const targetKind = byId<HTMLSelectElement>("target-kind")
  const targetHttpFields = byId("target-http-fields")
  const targetTcpFields = byId("target-tcp-fields")
  const targetUrl = byId<HTMLInputElement>("target-url")
  const targetHost = byId<HTMLInputElement>("target-host")
  const targetPort = byId<HTMLInputElement>("target-port")
  const targetInterval = byId<HTMLInputElement>("target-interval")
  const targetIntervalHint = byId("target-interval-hint")
  const targetTimeout = byId<HTMLInputElement>("target-timeout")
  const targetCheckStatus = byId<HTMLInputElement>("target-check-status")
  const targetExpectedStatus = byId<HTMLInputElement>("target-expected-status")
  const targetError = byId("target-error")
  const targetSubmit = byId<HTMLButtonElement>("target-submit")

  const childDialog = byId<HTMLDialogElement>("child-dialog")
  const childForm = byId<HTMLFormElement>("child-form")
  const childName = byId<HTMLInputElement>("child-name")
  const childPassword = byId<HTMLInputElement>("child-password")
  const childUrl = byId<HTMLInputElement>("child-raw-url")
  const childError = byId("child-error")
  const childSubmit = byId<HTMLButtonElement>("child-submit")

  const loginForm = byId<HTMLFormElement>("login-form")
  const passwordInput = byId<HTMLInputElement>("admin-password")
  const loginError = byId("login-error")
  const loginSubmit = byId<HTMLButtonElement>("login-submit")

  const probeNameInput = byId<HTMLInputElement>("probe-name")
  const rawAuthSwitch = byId<HTMLButtonElement>("raw-auth-switch")
  const defaultIntervalInput = byId<HTMLInputElement>("default-interval")
  const defaultIntervalPreview = byId("default-interval-preview")

  const showView = (view: keyof typeof views) => {
    for (const [name, node] of Object.entries(views)) {
      setHidden(node, name !== view)
    }
  }

  const setBanner = (message: string | null) => {
    bannerError = message
    setText(byId("admin-banner-message"), message ?? "")
    setHidden(byId("admin-banner"), !message)
  }

  const applyAdminState = (next: AdminStateView) => {
    admin = next
    setBanner(null)
    renderAdmin()
  }

  const updateIntervalHint = () => {
    const value = parseInteger(targetInterval.value)
    const valid =
      value !== null && value >= 1_000 && value <= RANGE_MS_MAX && value % 1_000 === 0
    setText(targetIntervalHint, valid ? formatMs(value) : "—")
  }

  const syncStatusCheckField = () => {
    targetExpectedStatus.disabled = !targetCheckStatus.checked
  }

  const syncTargetKindFields = () => {
    const kind = targetKind.value as TargetKind
    setHidden(targetHttpFields, kind !== "http")
    setHidden(targetTcpFields, kind !== "tcp")
    syncStatusCheckField()
  }

  function openTargetDialog(target: AdminTargetView | null): void {
    if (!admin) return
    editingTarget = target
    const editing = target !== null
    setText(targetDialogTitle, editing ? "编辑目标" : "添加目标")
    setText(targetSubmit, editing ? "保存" : "添加")
    targetName.value = target?.name ?? ""
    targetKind.value = target?.kind ?? "http"
    targetUrl.value = target?.url ?? ""
    targetHost.value = target?.host ?? ""
    targetPort.value = target?.port != null ? String(target.port) : ""
    targetInterval.value = String(
      (target?.interval_secs ?? admin.probe_interval_secs) * 1_000
    )
    targetTimeout.value = String(target?.timeout_ms ?? admin.timeout_ms)
    targetCheckStatus.checked = target?.check_status ?? true
    targetExpectedStatus.value = target?.expected_status ?? DEFAULT_EXPECTED_STATUS
    syncTargetKindFields()
    syncStatusCheckField()
    updateIntervalHint()
    setAlert(targetError, null)
    targetDialog.showModal()
    if (!editing) targetName.focus()
  }

  function openChildDialog(): void {
    childName.value = ""
    childPassword.value = ""
    childUrl.value = ""
    setAlert(childError, null)
    childDialog.showModal()
    childName.focus()
  }

  async function reloadAdmin(force: boolean): Promise<void> {
    if (auth !== "authenticated") return
    if (!force && !canRefreshAdmin()) return
    const seq = ++requestSeq
    try {
      const next = await fetchAdminState()
      if (seq !== requestSeq || auth !== "authenticated") return
      admin = next
      setBanner(null)
      renderAdmin()
    } catch (caught) {
      if (seq !== requestSeq) return
      if (caught instanceof ApiError && caught.status === 401) {
        expireSession(true)
        return
      }
      if (admin) {
        setBanner(errorMessage(caught))
        renderAdmin()
      }
    }
  }

  function canRefreshAdmin(): boolean {
    if (document.querySelector("dialog[open]")) return false
    const active = document.activeElement
    if (
      active instanceof HTMLElement &&
      views.main.contains(active) &&
      active.matches("input, textarea, select")
    ) {
      return false
    }
    return true
  }

  function closeDialogs(): void {
    for (const dialog of Array.from(document.querySelectorAll<HTMLDialogElement>("dialog[open]"))) {
      dialog.close()
    }
  }

  function expireSession(showMessage: boolean): void {
    closeDialogs()
    admin = null
    auth = "login"
    setBanner(null)
    if (showMessage) toast("登录已过期，请重新登录", true)
    showLogin()
  }

  function showChecking(): void {
    auth = "checking"
    setAdminHeaderActions(false)
    showView("checking")
  }

  function showConnectError(message: string): void {
    setText(byId("admin-connect-error-message"), message)
    setAdminHeaderActions(false)
    showView("connectError")
  }

  function showLogin(): void {
    auth = "login"
    setAdminHeaderActions(false)
    setAlert(loginError, null)
    passwordInput.value = ""
    showView("login")
    window.setTimeout(() => passwordInput.focus(), 0)
  }

  function showAdmin(): void {
    if (!admin) return
    auth = "authenticated"
    setAdminHeaderActions(true)
    showView("main")
    renderAdmin()
  }

  function renderAdmin(): void {
    if (!admin) return
    const state = admin
    setBanner(bannerError)
    setText(byId("admin-heading"), state.probe_name || "探针管理")
    setText(
      byId("admin-subheading"),
      `${state.bind} · HTTP ${state.http_port}${state.https_enabled ? ` · HTTPS ${state.https_port}` : ""}`
    )
    setText(byId("tab-targets-count"), String(state.targets.length))
    setText(byId("tab-children-count"), String(state.children.length))

    const tabs: Array<{ id: TabId; button: HTMLButtonElement; panel: HTMLElement }> = [
      { id: "targets", button: byId("tab-targets"), panel: byId("panel-targets") },
      { id: "children", button: byId("tab-children"), panel: byId("panel-children") },
      { id: "settings", button: byId("tab-settings"), panel: byId("panel-settings") },
    ]
    for (const tab of tabs) {
      tab.button.setAttribute("aria-selected", tab.id === currentTab ? "true" : "false")
      setHidden(tab.panel, tab.id !== currentTab)
    }

    if (currentTab === "targets") renderTargets(state)
    else if (currentTab === "children") renderChildren(state)
    else renderSettings(state)
  }

  function renderTargets(state: AdminStateView): void {
    setText(byId("targets-count"), `${state.targets.length} 个`)
    setHidden(byId("admin-targets-empty"), state.targets.length > 0)
    const list = byId("admin-target-list")
    setHidden(list, state.targets.length === 0)

    const active = new Set<string>()
    for (const target of state.targets) {
      active.add(target.id)
      let row = targetRows.get(target.id)
      if (!row) {
        row = new AdminTargetRow(
          target,
          (value) => openTargetDialog(value),
          (value) => void deleteTarget(value)
        )
        targetRows.set(target.id, row)
        list.appendChild(row.root)
      } else {
        row.update(target)
      }
    }
    for (const [id, row] of targetRows) {
      if (!active.has(id)) {
        row.root.remove()
        targetRows.delete(id)
      }
    }
  }

  function renderChildren(state: AdminStateView): void {
    setText(byId("children-count"), `${state.children.length} 个`)
    setHidden(byId("admin-children-empty"), state.children.length > 0)
    const list = byId("admin-child-list")
    setHidden(list, state.children.length === 0)

    const active = new Set<string>()
    for (const child of state.children) {
      active.add(child.id)
      let row = childRows.get(child.id)
      if (!row) {
        row = new AdminChildRow(child, (value) => void deleteChild(value))
        childRows.set(child.id, row)
        list.appendChild(row.root)
      } else {
        row.update(child)
      }
    }
    for (const [id, row] of childRows) {
      if (!active.has(id)) {
        row.root.remove()
        childRows.delete(id)
      }
    }
  }

  function updateDefaultIntervalPreview(): void {
    const value = parseInteger(defaultIntervalInput.value)
    const valid =
      value !== null && value >= 1_000 && value <= RANGE_MS_MAX && value % 1_000 === 0
    setText(defaultIntervalPreview, valid ? formatMs(value) : "")
  }

  function renderSettings(state: AdminStateView): void {
    if (document.activeElement !== probeNameInput) probeNameInput.value = state.probe_name
    if (document.activeElement !== defaultIntervalInput) {
      defaultIntervalInput.value = String(state.probe_interval_secs * 1_000)
    }
    updateDefaultIntervalPreview()
    rawAuthSwitch.disabled = false
    rawAuthSwitch.setAttribute("aria-checked", state.raw_requires_auth ? "true" : "false")
    const listenerText = [
      `监听 ${state.bind}（IPv4/IPv6 双栈）`,
      `HTTP ${state.http_port}（HTTP/1.1 + HTTP/2）`,
      state.https_enabled
        ? `HTTPS ${state.https_port}（ALPN h2）`
        : `HTTPS ${state.https_port}（未启用）`,
      state.https_enabled
        ? state.hsts
          ? `HSTS ${formatInterval(state.hsts_max_age_secs)}`
          : "HSTS 关闭"
        : null,
      `子探针每 ${formatInterval(state.child_poll_interval_secs)} 拉取`,
    ]
      .filter((part): part is string => Boolean(part))
      .join(" · ")
    setText(byId("listener-info"), listenerText)
  }

  async function refreshAfterMutation(): Promise<void> {
    const next = await fetchAdminState()
    applyAdminState(next)
  }

  async function deleteTarget(target: AdminTargetView): Promise<void> {
    const confirmed = await confirmDialog({
      title: "删除目标",
      description: `删除“${target.name}”及其历史趋势数据？`,
      confirmLabel: "删除",
    })
    if (!confirmed) return
    try {
      await api<{ ok: boolean }>("/api/admin/targets/delete", {
        method: "POST",
        body: { id: target.id },
      })
      toast("已删除目标")
      await refreshAfterMutation()
    } catch (caught) {
      reportAdminError(caught, () => expireSession(true))
    }
  }

  async function deleteChild(child: AdminChildView): Promise<void> {
    const confirmed = await confirmDialog({
      title: "删除子探针",
      description: `删除“${child.name}”及其本地历史缓存？`,
      confirmLabel: "删除",
    })
    if (!confirmed) return
    try {
      await api<{ ok: boolean }>("/api/admin/children/delete", {
        method: "POST",
        body: { id: child.id },
      })
      toast("已删除子探针")
      await refreshAfterMutation()
    } catch (caught) {
      reportAdminError(caught, () => expireSession(true))
    }
  }

  // ---- static event bindings ----------------------------------------------

  loginForm.addEventListener("submit", (event) => {
    event.preventDefault()
    setAlert(loginError, null)
    if (!passwordInput.value) {
      setAlert(loginError, "请输入管理密码")
      return
    }
    loginSubmit.disabled = true
    setText(loginSubmit, "登录中…")
    void loginAdmin(passwordInput.value)
      .then(async () => {
        const next = await fetchAdminState()
        admin = next
        setBanner(null)
        toast("已登录")
        showAdmin()
      })
      .catch((caught: unknown) => setAlert(loginError, errorMessage(caught)))
      .finally(() => {
        loginSubmit.disabled = false
        setText(loginSubmit, "登录")
      })
  })

  byId("admin-connect-retry").addEventListener("click", () => void checkSession())
  byId("admin-banner-retry").addEventListener("click", () => void reloadAdmin(true))

  byId("admin-refresh").addEventListener("click", () => {
    const button = byId<HTMLButtonElement>("admin-refresh")
    const icon = query<SVGElement>(button, "svg")
    button.disabled = true
    icon.classList.add("animate-spin")
    void reloadAdmin(true).finally(() => {
      button.disabled = false
      icon.classList.remove("animate-spin")
    })
  })

  byId("admin-logout").addEventListener("click", () => {
    void logoutAdmin()
      .catch((caught: unknown) => {
        if (!(caught instanceof ApiError && caught.status === 401)) {
          toast(errorMessage(caught), true)
        }
      })
      .finally(() => {
        toast("已退出登录")
        expireSession(false)
      })
  })

  for (const tab of [
    { id: "targets" as const, button: byId("tab-targets") },
    { id: "children" as const, button: byId("tab-children") },
    { id: "settings" as const, button: byId("tab-settings") },
  ]) {
    tab.button.addEventListener("click", () => {
      currentTab = tab.id
      renderAdmin()
    })
  }

  byId("add-target-button").addEventListener("click", () => openTargetDialog(null))
  byId("add-child-button").addEventListener("click", openChildDialog)
  byId("target-cancel").addEventListener("click", () => targetDialog.close())
  byId("child-cancel").addEventListener("click", () => childDialog.close())
  targetKind.addEventListener("change", syncTargetKindFields)
  targetCheckStatus.addEventListener("change", syncStatusCheckField)
  targetInterval.addEventListener("input", updateIntervalHint)

  targetForm.addEventListener("submit", (event) => {
    event.preventDefault()
    setAlert(targetError, null)
    const name = targetName.value.trim()
    if (!name) {
      setAlert(targetError, "请填写目标名称")
      return
    }
    if (name.length > 100) {
      setAlert(targetError, "名称最多 100 个字符")
      return
    }
    const kind = targetKind.value as TargetKind
    let destinationPayload: Record<string, unknown>
    if (kind === "http") {
      const url = targetUrl.value.trim()
      if (!isHttpUrl(url)) {
        setAlert(targetError, "请填写合法的 HTTP/HTTPS URL")
        return
      }
      const checkStatus = targetCheckStatus.checked
      const expectedStatus = targetExpectedStatus.value.trim()
      if (checkStatus && !expectedStatus) {
        setAlert(targetError, "开启状态码校验时请填写期望状态码")
        return
      }
      destinationPayload = {
        url,
        check_status: checkStatus,
        expected_status: expectedStatus,
      }
    } else {
      const host = targetHost.value.trim()
      if (!host) {
        setAlert(targetError, "请填写主机名或 IP")
        return
      }
      const port = parseInteger(targetPort.value)
      if (port === null || port < 1 || port > 65_535) {
        setAlert(targetError, "端口需为 1–65535 的整数")
        return
      }
      destinationPayload = { host, port }
    }
    const intervalMs = parseInteger(targetInterval.value)
    if (
      intervalMs === null ||
      intervalMs < 1_000 ||
      intervalMs > RANGE_MS_MAX ||
      intervalMs % 1_000 !== 0
    ) {
      setAlert(targetError, "探测间隔需为 1000–86400000 的整数（ms，且为 1000 的倍数）")
      return
    }
    const interval = intervalMs / 1_000
    const timeout = parseInteger(targetTimeout.value)
    if (timeout === null || timeout < 10 || timeout > 600_000) {
      setAlert(targetError, "超时需为 10–600000 的整数（ms）")
      return
    }

    const editing = editingTarget !== null
    const payload: Record<string, unknown> = {
      name,
      kind,
      interval_secs: interval,
      timeout_ms: timeout,
      ...destinationPayload,
    }
    if (editingTarget) payload.id = editingTarget.id
    const endpoint = editing ? "/api/admin/targets/update" : "/api/admin/targets"
    targetSubmit.disabled = true
    setText(targetSubmit, editing ? "保存中…" : "添加中…")
    void api(endpoint, { method: "POST", body: payload })
      .then(async () => {
        toast(editing ? "已更新目标" : "已添加目标")
        targetDialog.close()
        await refreshAfterMutation()
      })
      .catch((caught: unknown) => {
        if (caught instanceof ApiError && caught.status === 401) {
          targetDialog.close()
          reportAdminError(caught, () => expireSession(true))
          return
        }
        setAlert(targetError, errorMessage(caught))
      })
      .finally(() => {
        targetSubmit.disabled = false
        setText(targetSubmit, editing ? "保存" : "添加")
      })
  })

  childForm.addEventListener("submit", (event) => {
    event.preventDefault()
    setAlert(childError, null)
    const name = childName.value.trim()
    if (!name) {
      setAlert(childError, "请填写子探针名称")
      return
    }
    if (name.length > 100) {
      setAlert(childError, "名称最多 100 个字符")
      return
    }
    const rawUrl = childUrl.value.trim()
    if (!isHttpUrl(rawUrl)) {
      setAlert(childError, "请填写合法的 HTTP/HTTPS Raw 地址")
      return
    }
    try {
      const parsed = new URL(rawUrl)
      if (parsed.username || parsed.password) {
        setAlert(childError, "Raw 地址不能包含用户名或密码")
        return
      }
      if (parsed.search || parsed.hash) {
        setAlert(childError, "Raw 地址不能包含查询参数或片段")
        return
      }
    } catch {
      setAlert(childError, "请填写合法的 HTTP/HTTPS Raw 地址")
      return
    }
    const password = childPassword.value
    if (password.length > 0 && (password.length < 8 || password.length > 128)) {
      setAlert(childError, "访问密码长度需为 8–128 个字符")
      return
    }
    const payload: Record<string, unknown> = { name, raw_url: rawUrl }
    if (password.length > 0) payload.password = password
    childSubmit.disabled = true
    setText(childSubmit, "添加中…")
    void api<AdminChildView>("/api/admin/children", { method: "POST", body: payload })
      .then(async () => {
        toast("已添加子探针")
        childDialog.close()
        await refreshAfterMutation()
      })
      .catch((caught: unknown) => {
        if (caught instanceof ApiError && caught.status === 401) {
          childDialog.close()
          reportAdminError(caught, () => expireSession(true))
          return
        }
        setAlert(childError, errorMessage(caught))
      })
      .finally(() => {
        childSubmit.disabled = false
        setText(childSubmit, "添加")
      })
  })

  byId<HTMLFormElement>("probe-name-form").addEventListener("submit", (event) => {
    event.preventDefault()
    const trimmed = probeNameInput.value.trim()
    if (!trimmed) {
      toast("探针名称不能为空", true)
      return
    }
    if (trimmed.length > 64) {
      toast("探针名称最多 64 个字符", true)
      return
    }
    withBusy(byId("probe-name-save"), async () => {
      try {
        const next = await api<AdminStateView>("/api/admin/settings", {
          method: "POST",
          body: { probe_name: trimmed },
        })
        toast("已保存探针名称")
        applyAdminState(next)
      } catch (caught) {
        reportAdminError(caught, () => expireSession(true))
      }
    })
  })

  rawAuthSwitch.addEventListener("click", () => {
    if (!admin) return
    rawAuthSwitch.disabled = true
    void api<AdminStateView>("/api/admin/settings", {
      method: "POST",
      body: { raw_requires_auth: !admin.raw_requires_auth },
    })
      .then((next) => {
        toast(next.raw_requires_auth ? "已开启 /raw 认证" : "已关闭 /raw 认证")
        applyAdminState(next)
      })
      .catch((caught: unknown) => {
        rawAuthSwitch.disabled = false
        reportAdminError(caught, () => expireSession(true))
      })
  })

  defaultIntervalInput.addEventListener("input", updateDefaultIntervalPreview)
  byId<HTMLFormElement>("default-interval-form").addEventListener("submit", (event) => {
    event.preventDefault()
    const value = parseInteger(defaultIntervalInput.value)
    if (
      value === null ||
      value < 1_000 ||
      value > RANGE_MS_MAX ||
      value % 1_000 !== 0
    ) {
      toast("默认间隔需为 1000–86400000 的整数（ms，且为 1000 的倍数）", true)
      return
    }
    withBusy(byId("default-interval-save"), async () => {
      try {
        const next = await api<AdminStateView>("/api/admin/settings", {
          method: "POST",
          body: { probe_interval_secs: value / 1_000 },
        })
        toast("已保存默认探测间隔")
        applyAdminState(next)
      } catch (caught) {
        reportAdminError(caught, () => expireSession(true))
      }
    })
  })

  // ---- lifecycle -----------------------------------------------------------

  async function checkSession(): Promise<void> {
    showChecking()
    try {
      const next = await fetchAdminState()
      admin = next
      setBanner(null)
      showAdmin()
    } catch (caught) {
      if (caught instanceof ApiError && caught.status === 401) {
        showLogin()
      } else {
        showConnectError(errorMessage(caught))
      }
    }
  }

  startVisiblePolling(() => {
    if (auth === "authenticated") void reloadAdmin(false)
  }, 10_000)

  void checkSession()
}
