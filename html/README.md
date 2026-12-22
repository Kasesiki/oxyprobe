# OxyProbe 前端

由 Bun + Vite + TypeScript + Tailwind CSS 构建，不使用 React。`bun run build` 生成的 `dist/` 会被 `build.rs` 嵌入到 Rust 二进制中，由探针在 `/static/` 下提供。

```bash
bun install
bun run build     # tsc --noEmit && vite build
bun run typecheck
```

- **静态 DOM 优先**：完整页面骨架、表单、弹窗和 `<template>` 模板都写在 `html/index.html` 中，`src/lib/dom.ts` 只做查询、文本/状态更新和模板克隆；刷新时按键复用卡片、图例行、表格行、折线路径和悬停行，不用 TS 每次重建整棵 DOM，更不会在每个目标卡片里重复创建表单。
- 总览页 `/`：每个目标独占一整行卡片和全宽多节点 SVG 折线图，带 Y 轴刻度、时间范围选择、SLA/平均/最低/最高统计、图例与悬停提示。服务端通过 `/api/history?since=...&points=240` 聚合数据，前端再按实际图表宽度降采样到最多 160 个点；历史跨度不足所选范围时自动缩放 X 轴。失败点只有 `latency_ms: null`，不再有 `ok` 字段；失败标记按空延迟或聚合桶的 `failures` 计数绘制。
- 所有前端延迟、图表刻度与时长显示统一为 `ms`，不会出现秒或 `s` 单位；后台探测间隔输入也以 `ms` 填写（提交时转换为配置里的 `interval_secs`，必须是 `1000 ms` 的整数倍）。
- 管理页 `/admin`：登录、目标（新增/全字段编辑/删除）、子探针与节点设置；编辑表单使用预置的 `<dialog>`，页面轮询只更新现有行内容。HTTP 目标可设置是否校验状态码以及期望状态码（支持 `200`、`200,204`、`301-308` 等写法）。
- 样式沿用 shadcn/ui 的设计语言与 CSS 变量，但组件由原生 DOM 与 Tailwind 实现（shadcn 组件本身依赖 React）。
- 构建产物入口为 `html/dist/index.html`，Rust 侧先执行前端构建再 `cargo build` / `cargo test`。

开发时可以先 `bun run dev`，然后自行把 `/api`、`/raw` 代理到本地探针；发布的二进制始终使用内嵌的 `dist/`。
