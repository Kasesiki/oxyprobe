# OxyProbe

轻量、单二进制的 HTTP/TCP 可用性探针：后端使用 Rust + hyper，前端由 Bun + Vite + 原生 TypeScript + Tailwind CSS 构建并内嵌进二进制

- 监听与协议：默认同时接受 IPv4/IPv6，支持 **HTTP/1.1 和 HTTP/2**（HTTP 支持 h2c prior knowledge，HTTPS 通过 ALPN 协商 h2）。
- 内置 **HTTPS 与 HSTS**：在配置文件填写合法的 `https_cert` / `https_key` 即启用 HTTPS，未填写则只监听 HTTP

## 快速开始

```bash
cd html && bun install && bun run build && cd ..

cargo run --release 
```

### 配置字段

| 字段 | 默认值 | 说明 |
| --- | --- | --- |
| `bind` | `::` | 监听 IP（只填 IP，也接受 `[::]` 写法）。默认 `::` 会显式开启 IPv4/IPv6 双栈；也可填 `127.0.0.1`（仅本机）或 `0.0.0.0`（仅 IPv4）。端口由 `http_port` / `https_port` 指定。 |
| `http_port` | `8787` | HTTP 监听端口（1–65535），始终启用。 |
| `https_port` | `8443` | HTTPS 监听端口（1–65535）；仅在同时填写 `https_cert` 与 `https_key` 时启用，且必须与 `http_port` 不同。 |
| `https_cert` | 未设置 | HTTPS 证书链，可填 **PEM 文件路径** 或 **内联 PEM 文本**。 |
| `https_key` | 未设置 | HTTPS 私钥，可填 **PEM 文件路径** 或 **内联 PEM 文本**。仅填其中一个会报错。 |
| `hsts` | `true` | HTTPS（或 `X-Forwarded-Proto: https`）响应是否发送 HSTS。 |
| `hsts_max_age_secs` | `31536000` | HSTS `max-age`（1–63072000 秒）。 |
| `hsts_include_subdomains` | `false` | 是否给 HSTS 追加 `includeSubDomains`。 |
| `probe_name` | `local` | 本节点名称；可在后台修改；显示在总览和 `/raw` 的 `probe_name` 中。 |
| `admin_password` | 随机 24 位字母数字 | 管理密码；开启 `/raw` 认证后也作为 `X-Admin-Password` 的校验值。 |
| `raw_requires_auth` | `false` | 为 `true` 时访问 `/raw` 需要有效登录 Cookie 或正确的 `X-Admin-Password` 请求头；后台切换后立即持久化。 |
| `probe_interval_secs` | `3600` | **新目标**的默认探测间隔（1–86400 秒）；修改它不会改变已有目标。 |
| `child_poll_interval_secs` | `30` | 拉取每个子探针 `/raw` 的间隔（1–86400 秒）。 |
| `timeout_ms` | `5000` | 默认单次尝试超时（10–600000 ms）；添加目标时未指定则使用它；子探针 `/raw` 请求也使用它作为总超时。 |
| `targets` | `[]` | 本机监控目标列表。 |
| `children` | `[]` | 子探针列表。 |

示例配置：

```json
{
  "bind": "::",
  "http_port": 8787,
  "https_port": 8443,
  "https_cert": "/etc/oxyprobe/fullchain.pem",
  "https_key": "/etc/oxyprobe/privkey.pem",
  "hsts": true,
  "hsts_max_age_secs": 31536000,
  "hsts_include_subdomains": false,
  "probe_name": "上海-01",
  "admin_password": "change-me-please-123",
  "raw_requires_auth": true,
  "probe_interval_secs": 3600,
  "child_poll_interval_secs": 30,
  "timeout_ms": 5000,
  "targets": [],
  "children": []
}
```

要启用 HTTPS，同时填写 `https_cert` 与 `https_key` 即可；也可以直接填内联 PEM（JSON 字符串中用 `\n` 表示换行）。不填这两项时 `https_port` 不监听，只提供 HTTP。证书读取失败、PEM 无法解析、证书与私钥不匹配、只填了一个字段、两个端口相同都会在启动时报错。HTTPS 与 HTTP 可以同时监听，默认使用同一 `bind` IP。

## 探测规则

- 每一轮固定执行 **3 次**探测，不会在第一次失败时提前结束；3 次全部成功才判定为 `up`，延迟取 3 个成功样本的算术平均值（`latency_ms`），同时返回原始样本（`latency_samples_ms`）。只要有失败，本轮就判定为失败，`last_error` 会写出真实计数与每次失败原因，例如 `3/3 次探测失败（第 1 次：…；第 2 次：…；第 3 次：…）` 或 `1/3 次探测失败（…）`。
- HTTP 目标使用 GET，不跟随重定向，不读取响应体。默认校验状态码，`expected_status` 默认 `200-399`；可按目标关闭 `check_status`（此时任意 HTTP 响应都算可达）或改为单个/多个/区间期望状态码。TCP 目标只验证 TCP 连接成功。
- 每个目标有独立的 `timeout_ms` 和 `interval_secs`。默认每 **1 小时**探测一次。后台目标卡片只放摘要与图标操作，点击“编辑”在弹窗里可修改**全部字段**（名称、类型、URL/host+port、间隔、超时）；修改即时持久化并由调度器生效，无需重启。
- 修改名称/间隔保留当前状态与历史；修改连通性相关字段（类型、地址、超时、HTTP 状态码校验设置）会把运行时重置为 `pending` 并立即探测，历史仍保留；正在进行的旧探测结果会因配置已变化而被丢弃。
- 新建目标或进程启动时，`pending` 目标会立即探测一次，之后按目标自己的间隔调度；重启不会保留内存状态，但历史采样仍在。
- **失败不会暂停或卡死目标**：一轮探测的 3 次尝试全部结束后，若失败则将目标标记为 `down` 并写入失败历史点，然后等待下一个 `interval_secs` 继续探测；下一次成功会自动恢复为 `up`，无需手动重置。已移除 `failure_limit`、`suspended` 状态和 `/api/admin/targets/reset`。
- 子探针按 `child_poll_interval_secs` 拉取。拉取失败时保留上次成功快照并在界面标记为“缓存”；失败状态不会新增历史点。拉取成功时会把 `/raw` 中每个目标最近的采样按原始**绝对 Unix 时间戳**合并进本机历史，因此即使子探针的探测间隔短于父节点轮询间隔，也不会漏掉中间轮次；自回环节点因此与本机源得到完全一致的采样时间戳和结果。旧版子探针没有 `history` 字段时退回使用其当前快照。
- `/raw` 只导出本机 `targets`，绝不递归包含子探针；子探针响应体上限 4 MiB，目标数量上限 500，每个目标最多同步最近 64 个采样，拉取最多跟随 5 次重定向。


## API 一览

| 方法与路径 | 认证 | 说明 |
| --- | --- | --- |
| `GET /`、`GET /admin` | 公开 | 同一个内嵌前端壳，前端按路径渲染总览或后台。 |
| `GET /static/*` | 公开 | 内嵌的前端 JS/CSS 等构建产物；不存在的路径返回 404。 |
| `GET /api/history?since=&limit=&points=` | 公开 | 目标视角的当前状态、汇总统计与历史序列（已脱敏）；`since` 为起始时间，`limit` 为每个节点系列最近原始点数，`points` 为服务端图表聚合上限。 |
| `GET /raw` | 可选 | 最小化导出本机目标状态；`raw_requires_auth` 开启时接受 Cookie 或 `X-Admin-Password` 请求头。 |
| `POST /api/admin/login` | 公开 | JSON `{ "password": "..." }`，成功后设置会话 Cookie。 |
| `POST /api/admin/logout` | Cookie | 删除内存会话并清除 Cookie。 |
| `GET /api/admin/state` | Cookie | 后台完整状态；包含监听端口/HTTPS/HSTS 配置、目标含 `url`/`host`/`port`/`destination`/`interval_secs`/`check_status`/`expected_status`，子探针含 `raw_url`、`has_password`。 |
| `POST /api/admin/targets` | Cookie | 添加目标。字段：`name`、`kind`、`url` 或 `host`+`port`，可选 `interval_secs`、`timeout_ms`、`check_status`、`expected_status`（缺省使用配置值）。返回 `201`。 |
| `POST /api/admin/targets/update` | Cookie | 全字段编辑（省略的字段保持原值）：`id`、`name`、`kind`、`url`、`host`、`port`、`interval_secs`、`timeout_ms`、`check_status`、`expected_status`。返回最新后台状态。 |
| `POST /api/admin/targets/delete` | Cookie | JSON `{ "id": "..." }`；同时删除其历史。 |
| `POST /api/admin/children` | Cookie | JSON `{ "name": "...", "raw_url": "...", "password": "..." }`（`password` 可省略）；返回 `201`。 |
| `POST /api/admin/children/delete` | Cookie | JSON `{ "id": "..." }`；同时删除其本地缓存历史。 |
| `POST /api/admin/settings` | Cookie | 任意组合：`probe_name`、`raw_requires_auth`、`probe_interval_secs`（新目标默认间隔）；返回最新后台状态。 |
