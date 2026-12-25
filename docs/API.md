# CloudNProxy HTTP / SSE API 使用与运维指南（v1）

- **目标产品版本**：`v0.3.0`；**API 版本**：`v1`；**OpenAPI 版本**：`3.0.3`
- **机器可读唯一契约**：[`docs/openapi.yaml`](./openapi.yaml)（所有请求/响应/事件的字段、类型、`required`、`nullable` 与 Schema 约束以该文件为准，本文不重复维护第二份 JSON Schema）。
- **实施基线权威文档**：仓库根目录 [`重构文档v0.1.md`](../重构文档v0.1.md)（文件名为 v0.1，正文内容即 v1.0 实施基线）。实现与契约冲突时不得自行二选一，必须先在 PR 中明确修正契约或实现。

---

## 1. Base URL、运行时配置与通用规则

### 1.1 API 前缀与探针路径

- 业务接口默认前缀为 **`/api/v1`**。
- `GET /healthz` 与 `GET /readyz` 位于**源根路径**，不在 `/api/v1` 下。跨源部署时它们位于 API 服务的源根（例如 `https://api.example.com/healthz`）。
- 前端通过 `runtime-config.js` 配置 API 前缀（不含密钥）：

```js
window.__CLOUDNPROXY_CONFIG__ = {
  api_base_url: "/api/v1"
};
```

跨源部署示例：

```js
window.__CLOUDNPROXY_CONFIG__ = {
  api_base_url: "https://api.example.com/api/v1"
};
```

`api_base_url` 校验与规范化规则：

1. 只接受合法的 `http:` / `https:` 绝对 URL，或以单个 `/` 开头（禁止 `//` 协议相对地址）的同源相对路径前缀；拒绝 `javascript:`、`data:` 等协议。
2. 规范化时去掉末尾多余的 `/`（但根前缀 `/` 除外），后续登录、改密、业务请求和 SSE 全部复用同一基地址拼接器；`/healthz`、`/readyz` 从规范化后的 Origin（同源时即当前源）拼接。
3. 登录前或初始化时可调用公开的 `GET {api_base_url}/auth/state`，检查 `api_version === "v1"`，不匹配时提示前端包与后端版本不兼容（前端与后端应按同版本发布）。
4. **HTTPS 页面禁止调用明文 HTTP API**：浏览器混合内容（Mixed Content）策略会直接拦截 `https://` 页面对 `http://` 的请求。

前端启动时默认使用同源 `api_base_url: "/api/v1"`，对 `GET /auth/state` 做 **1 秒超时**的可用性检查；检查不带 JWT。超时、网络错误或地址配置无效时，登录页之前会显示“连接 t5d 后端”界面：

- 地址支持 `ip:port`、`domain:port`、`domain` 和 `[IPv6]:port`，不填写协议或路径；不带端口时使用对应协议的标准端口（HTTPS 443、HTTP 80）。
- TLS 开关有 `auto`（默认）、`on`、`off`。`auto` 在 HTTPS 页面只使用 HTTPS，在 HTTP 页面先尝试 HTTPS、网络/TLS/超时失败后回退 HTTP；`on` 只使用 HTTPS，`off` 只使用 HTTP 且不能用于 HTTPS 页面。
- 自适应连接的所有候选地址**共享 1 秒总超时预算**，不会把每个地址分别等待 1 秒。
- 只有 `api_version === "v1"` 的有效响应才视为连接成功。成功后登录、业务 JSON 请求和 SSE 都复用选中的基地址；跨源连接仍要求后端 `web.cors_origins` 精确允许前端 Origin。
- 成功地址保存在浏览器 `localStorage` 的 `cnp.apiBase`，地址表单与 TLS 模式分别使用 `cnp.backendAddress`、`cnp.backendTls`；`runtime-config.js` 不需要修改，也不会写入密码或 JWT。“重试同源连接”会清除这些覆盖并恢复 `/api/v1`。
- `t5d` 启动时在标准输出和日志中显示 `t5d Web 地址: ip:port`，IPv6 使用 `[地址]:端口` 形式。`t5d` 本身仍不终结 TLS；手动界面的 HTTPS 地址应由 TLS 反向代理提供。

### 1.2 编码、命名、时间与空值

| 项目 | 约定 |
|---|---|
| 请求体格式 | `application/json`（服务端解析 JSON 后按 UTF-8 处理），必须设置 `Content-Type: application/json` |
| 成功响应格式 | **`application/json`**（UTF-8 编码；服务端实际 `Content-Type` 与 OpenAPI content key 均为 `application/json`，客户端判断类型时按媒体类型匹配包含 `application/json` 即可，不要要求字符串精确带 `charset=utf-8` 后缀）；`DELETE /api/v1/logs` 成功返回 `204` 空体（**不要调用 `response.json()`**）；SSE 为 `text/event-stream` |
| 错误格式 | RFC 9457 `application/problem+json`，附加稳定机器字段 `code` |
| 字段命名 | 一律 `snake_case`（如 `listen_port`、`base_revision`、`changed_fields`） |
| 绝对时间 | RFC 3339 UTC 字符串，如 `2026-12-25T08:00:00Z`；未发生的时间字段显式为 `null` |
| 数值与单位 | 字节 `*_bytes`、毫秒 `*_ms`、每秒字节速率 `*_bytes_per_second`；带宽另用 `speed_mbps`（Mbps，可空） |
| 请求字段严格性 | 所有请求 DTO 拒绝未知字段（`additionalProperties: false`），违规返回 400 `validation_failed`；除 `t5_auth` 外请求字段为 `null` 一律返回 400 |
| 响应字段兼容性 | v1 响应允许兼容新增字段，客户端**必须忽略未知响应字段**；所有可空响应字段都会出现在 JSON 中，无值时为显式 `null`，不会时而缺省时而 `null` |
| 请求体上限 | 统一 **1 MiB（1,048,576 字节）**，超限返回 413 `payload_too_large` |

其他通用行为：

- `GET` 请求不修改本地业务配置或递增 `revision`：`GET /update` 只对外发起 GitHub Release 查询并做短期缓存；`GET /interfaces` 每次请求重新枚举系统网卡。
- 节点（`/nodes`）与网卡（`/interfaces`）为小集合，全量返回，不引入游标分页。
- 日志返回包装对象 `{ "items": [...] }`，按时间**从旧到新**排列；`limit` 在级别与子串过滤之后取最新的 N 条。`GET /logs` 与 `DELETE /speed-urls` 对**未知查询参数**也会返回 400 `validation_failed`（防止参数名拼错被静默忽略）；`limit` 非整数或不在 1–2000 范围返回 400。

---

## 2. 端点总表与鉴权

鉴权方式说明：

- **公开**：无需 `Authorization` 头（`security: []`）。
- **Bearer**：要求 `Authorization: Bearer <token>`（HS256 JWT）。令牌无效、缺失或过期返回 `401`。
- **Bearer（兼容待改密）**：普通令牌与 `must_change_password=true` 的待改密令牌均可调用。

| 方法与路径（相对 `/api/v1` 前缀，`/healthz` 等除外） | 鉴权 | 成功响应 | 主要失败状态码 | 说明 |
|---|---|---|---|---|
| `GET /auth/state` | 公开 | 200 `AuthState` | — | 登录页公开状态与版本信息（`username/version/api_version`） |
| `POST /auth/login` | 公开 | 200 `LoginResult` | 400、401、413、429 | 登录；锁定 429 必带 `Retry-After` |
| `PUT /auth/password` | Bearer（兼容待改密） | 200 `LoginResult` | 400、401、413、500 | 改密、轮换 JWT 密钥、作废旧令牌并返回新令牌 |
| `GET /status` | Bearer | 200 `StatusPayload` | 401、403 | 聚合状态快照（引擎、统计、节点数、出站信息、活动测速 ID） |
| `GET /config` | Bearer | 200 `ConfigView` | 401、403 | 脱敏业务配置 |
| `PUT /config` | Bearer | 200 `ConfigView` | 400、401、403、409、413、500 | 整体替换 17 个普通可写字段 |
| `PATCH /config` | Bearer | 200 `ConfigView` | 400、401、403、409、413、500 | 部分更新业务配置字段 |
| `POST /proxy/start` | Bearer | 200 `EngineStatus` | 401、403、500 | 幂等启动引擎（无请求体） |
| `POST /proxy/stop` | Bearer | 200 `EngineStatus` | 401、403、500 | 幂等停止引擎（无请求体） |
| `GET /nodes` | Bearer | 200 `NodeList` | 401、403 | 节点库全量快照与节点/revision |
| `POST /nodes/resolve` | Bearer | 200 `ResolveResult` | 400、401、403、409、413、500、502（`resolve_failed`/`upstream_failed`）、504 | 解析域名并合并节点（`domain` 可省略） |
| `PUT /nodes/current` | Bearer | 200 `NodeSelection` | 400、401、403、404、409、413、500 | 手动选择并持久化节点 |
| `POST /nodes/benchmark` | Bearer | 200 `BenchResult` | 400、401、403、404、409、413、500 | 同步执行单节点测速（HTTP 等待结果） |
| `POST /benchmark-runs` | Bearer | 202 `BenchmarkRun`（带 `Location`） | 400、401、403、409、413、500 | 创建异步批量测速任务 |
| `GET /benchmark-runs/latest` | Bearer | 200 `BenchmarkRun` | 401、403、404 | 当前或最近一次测速任务；无记录 404 |
| `GET /benchmark-runs/{run_id}` | Bearer | 200 `BenchmarkRun` | 401、403、404 | 按 UUID 查询任务；仅保留当前/最近一次 |
| `GET /speed-urls` | Bearer | 200 `SpeedUrlList` | 401、403 | 当前测速链接与候选列表 |
| `PUT /speed-urls/current` | Bearer | 200 `SpeedUrlList` | 400、401、403、409、413、500 | 请求体 `{ "url": string }`；选择链接，不存在则添加 |
| `DELETE /speed-urls?url=...` | Bearer | 200 `SpeedUrlList` | 400、401、403、404、409、500 | 删除测速链接；URL 必须百分号编码 |
| `GET /interfaces` | Bearer | 200 `InterfaceList`（`{items: InterfaceInfo[]}`） | 401、403 | 重新枚举本机网卡 |
| `GET /logs?limit=&level=&q=` | Bearer | 200 `LogList`（`{items: LogLine[]}`） | 400、401、403 | 内存日志快照 |
| `DELETE /logs` | Bearer | **204 空体** | 401、403 | 清空内存日志，不删除磁盘日志文件、不递增 revision |
| `GET /update` | Bearer | 200 `UpdateInfo` | 401、403、502、504 | 查询 GitHub Release 更新（只查不装） |
| `POST /system/reset` | Bearer | 200 `ResetResult` | 400、401、403、409、413、500 | 按 4.5 节语义重置业务数据，完整保留 `[web]` |
| `GET /events` | Bearer | **200 `text/event-stream`** | 401、403 | SSE 实时事件流（见第 8 节） |
| `GET /healthz`（源根） | 公开 | 200 `{ "status": "ok" }` | — | 进程存活探针；引擎被用户停止后仍为 200 |
| `GET /readyz`（源根） | 公开 | 200 `{ "status": "ready" }` | — | 配置、Controller 与认证就绪；不泄露版本或路径 |

补充说明：

- **HTTP 405 方法不支持**：对已存在的路径使用表中未列出的 HTTP 方法调用（例如 `DELETE /api/v1/status`、`GET /api/v1/auth/login`）会返回 **`405`** `application/problem+json`，`code = "method_not_allowed"`。`docs/openapi.yaml` 中所有操作均已引用公共响应组件 `components.responses.MethodNotAllowed`；上表“主要失败状态码”列不逐行重复罗列 405（鉴权与路由匹配顺序下，未通过鉴权的请求仍优先返回 401/403，405 响应也可能带 CORS 头）。
- **CORS 预检 `OPTIONS`** 由后端统一中间件处理，不需要 Bearer，也不在每个路径的 OpenAPI 操作中重复列出。规则见第 9 节。
- 待改密令牌调用除 `PUT /api/v1/auth/password` 之外的任何受保护端点（包括 `/events` 与 `DELETE /logs`），均返回 `403` `password_change_required`。
- 不再提供 `GET /proxy` 等与 `/status` 重复的只读接口。

---

## 3. 错误模型（RFC 9457 Problem Details）

所有非 2xx 业务/鉴权/限流错误返回 `Content-Type: application/problem+json`：

```json
{
  "type": "urn:cloudnproxy:error:validation-failed",
  "title": "请求参数无效",
  "status": 400,
  "detail": "listen_port 必须在 1-65535 之间",
  "code": "validation_failed"
}
```

规则：

- **程序逻辑只判断 `status` 与 `code`**。`code` 为下划线命名（如 `config_conflict`），`type` URN 为连字符命名（如 `urn:cloudnproxy:error:config-conflict`）；不要通过解析 `type` 字符串推导 `code`。
- `title` 与 `detail` 只用于界面展示（可能本地化或调整文案），展示时必须转义或走 `textContent`，禁止直接插入 `innerHTML`。
- `detail`、`last_error`、测速 `error` 均不会包含 `password_hash`、`jwt_secret`、`t5_auth`、认证请求头或堆栈；服务端配置绝对路径（`config_path`）也不会出现在响应中。
- **例外场景**：
  - 反向代理自身拦截（如 nginx `client_max_body_size` 直接返回的 413，或代理 502/504 HTML 页）可能不是 `application/problem+json`。客户端解析错误时先检查 `Content-Type` 是否包含 `application/problem+json` 或 `json`，解析失败则回退为通用 `internal_error`/`upstream_failed` 视图并展示 HTTP 状态码。
  - CORS 预检失败在浏览器 `fetch` 中通常表现为网络层 `TypeError: Failed to fetch`（浏览器隐藏跨源响应细节），不会把 Problem JSON 暴露给页面 JS。

### 3.1 完整 HTTP 状态码与 `code` 对照表

| HTTP | `code` | 使用场景与客户端动作 |
|---|---|---|
| 400 | `malformed_json` | 请求体不是合法 JSON、空 body（对要求 body 的端点）或 Content-Type 无法解析；检查请求序列化 |
| 400 | `validation_failed` | 字段缺失（含 PUT 缺普通字段）、未知字段、非法 `null`、`base_revision` 小于 1（如 `base_revision=0`）、`log_level` 非小写枚举值、范围/长度越界、普通业务配置字段与跨字段组合校验失败（如 `chain_enabled=true` 但 `chain_addr` 非合法 `host:port`；`PATCH/PUT /config` 的所有配置字段及组合校验失败统一收敛为此码）、删最后一条测速链接、重置确认串不对 |
| 400 | `invalid_config` | 配置文件读取/解析阶段或无法按普通字段校验归类的特定配置错误（`PATCH/PUT /api/v1/config` 的字段/组合校验失败**不返回此码**，统一为 `validation_failed`） |
| 400 | `invalid_speed_url` | 测速链接不是 `http://` 或 `https://` 开头、按 Unicode 字符数计长度超过 2048 或为空 |
| 400 | `no_nodes_to_benchmark` | 批量测速按 `only_missing` 筛选后没有可测节点 |
| 401 | `unauthorized` | 缺少 Bearer 头、令牌签名错误、令牌已过期或改密轮换密钥后旧令牌失效；清理本地令牌并跳转登录页 |
| 401 | `invalid_credentials` | 登录用户名或密码错误（未触发锁定时）；保留在登录页并提示 |
| 403 | `password_change_required` | 初始密码尚未修改，当前令牌仅允许调用 `PUT /api/v1/auth/password`；跳转改密页 |
| 403 | `forbidden` | 访问被禁止（典型场景：允许的 Origin 发起了不允许方法/请求头的 CORS 预检，被拒绝时返回 403 `forbidden`） |
| 404 | `not_found` | 通用资源不存在或路径不属于 v1（例如请求了已下线的旧路由） |
| 404 | `node_not_found` | 目标 `ip:port` 不在节点库中；先刷新 `/nodes` |
| 404 | `speed_url_not_found` | `DELETE /speed-urls` 指定的 `url` 不在候选列表中；先刷新 `/speed-urls` |
| 404 | `benchmark_not_found` | 测速任务 ID 不存在、已被更新任务取代、从未运行或进程已重启；快照对齐时视为“当前无任务记录（`null`）” |
| 405 | `method_not_allowed` | 对已存在的路径使用了不支持的 HTTP 方法；检查请求方法拼写，修正客户端调用（对应公共响应组件 `MethodNotAllowed`） |
| 409 | `config_conflict` | `base_revision` 与服务端当前全局 `revision` 不一致；保留用户表单输入，重新拉取 `/config` 对比合并后再提交 |
| 409 | `benchmark_running` | 已有单节点或批量测速在运行：新的测速请求返回 409；测速期间的配置写入、节点解析、手动选节点、测速链接修改和重置同样返回 409 |
| 413 | `payload_too_large` | 请求体超过 1 MiB |
| 429 | `rate_limited` | 来源 IP 登录失败次数过多处于锁定期；**响应必带 `Retry-After` 响应头**（整数秒，建议客户端按 `max(1, retryAfter)` 等待） |
| 500 | `internal_error` | 未归类的本地处理错误 |
| 500 | `config_save_failed` | 配置文件原子写入失败（含测速结果持久化失败）；旧状态保持不变或已按契约回滚 |
| 500 | `apply_config_failed` | 候选配置应用/引擎重启失败（服务端尝试回滚旧配置与旧引擎） |
| 500 | `rollback_failed` | 配置应用失败后连回滚也失败；立即拉取 `/status` 查看 `engine.last_error` 并告警，不得当作成功 |
| 502 | `upstream_failed` | 外部上游服务不可用或返回非成功响应 |
| 502 | `resolve_failed` | 节点域名解析所有来源均失败 |
| 502 | `update_check_failed` | 查询 GitHub Releases 失败或 GitHub 返回错误 |
| 504 | `upstream_timeout` | 外部上游操作超时（如域名解析上游超时） |
| 504 | `update_check_timeout` | 查询 GitHub Release 超时 |

### 3.2 测速失败与 HTTP 错误的边界（重要）

节点不可达、CONNECT 失败、下载无数据等属于**已执行的测速结论**：

- 单节点接口 `POST /api/v1/nodes/benchmark` 返回 **HTTP 200**，且 `BenchResult.status = "failed"`、`error` 带原因（`latency_ms`/`speed_mbps` 可能为 `null`）。对应 `BenchmarkRun` 的 `failed` 计数加一，任务自身 `status` 最终为 `"completed"`。
- 只有请求本身校验失败（400）、目标不在节点库（404 `node_not_found`）、已有测速运行（409 `benchmark_running`）或服务端无法保存结果/执行异常（500 `config_save_failed` 等）才返回非 2xx。单节点保存失败时任务进入 `status="failed"` 并发送终态 `benchmark-done`。
- 批量任务中个别节点测速失败只累加 `succeeded`/`failed`/`completed` 计数并继续后续节点。`benchmark-done` 只表示“任务结束”，**不等于成功**：前端必须检查 `BenchmarkRun.status`（`completed` vs `failed`）与 `error` 字段。

### 3.3 客户端统一请求封装参考

以下是 `web/js/api.js` 可参考的最小行为骨架（不包含重试轰炸，业务冲突交由视图处理）：

```js
const TOKEN_KEY = "cloudnproxy.token";

export function getToken() {
  return localStorage.getItem(TOKEN_KEY);
}

export function setToken(token) {
  if (token) localStorage.setItem(TOKEN_KEY, token);
  else localStorage.removeItem(TOKEN_KEY);
}

export function normalizeApiBase(raw) {
  const base = String(raw || "/api/v1").trim().replace(/\/+$/, "") || "/api/v1";
  if (base.startsWith("/")) {
    if (base.startsWith("//")) throw new Error("api_base_url 禁止协议相对地址 //");
    return base;
  }
  const u = new URL(base);
  if (u.protocol !== "http:" && u.protocol !== "https:") {
    throw new Error("api_base_url 只允许 http: 或 https:");
  }
  return base;
}

export class ApiError extends Error {
  constructor(status, problem, retryAfter = null) {
    super(problem?.detail || problem?.title || `HTTP ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.code = problem?.code || (status === 401 ? "unauthorized" : "internal_error");
    this.problem = problem || null;
    this.retryAfter = retryAfter;
  }
}

export function createApiClient(apiBaseUrl) {
  const base = normalizeApiBase(apiBaseUrl);
  return async function apiFetch(path, { method = "GET", body, signal, headers = {}, timeoutMs = 60_000 } = {}) {
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(new DOMException("请求超时", "TimeoutError")), timeoutMs);
    const onAbort = () => ac.abort(signal?.reason);
    if (signal) {
      if (signal.aborted) ac.abort(signal.reason);
      else signal.addEventListener("abort", onAbort, { once: true });
    }
    try {
      const h = new Headers(headers);
      h.set("Accept", "application/json");
      const token = getToken();
      if (token) h.set("Authorization", `Bearer ${token}`);
      let payload;
      if (body !== undefined) {
        h.set("Content-Type", "application/json");
        payload = JSON.stringify(body);
      }
      const resp = await fetch(`${base}${path}`, { method, headers: h, body: payload, signal: ac.signal });
      if (resp.status === 204) return null;
      const ctype = resp.headers.get("content-type") || "";
      const retryAfterRaw = resp.headers.get("retry-after");
      const retryAfter = retryAfterRaw !== null ? Number.parseInt(retryAfterRaw, 10) : null;
      if (!resp.ok) {
        let problem = null;
        if (ctype.includes("json")) {
          try { problem = await resp.json(); } catch { /* 非标准 JSON 回退 */ }
        }
        throw new ApiError(resp.status, problem, Number.isFinite(retryAfter) ? retryAfter : null);
      }
      return ctype.includes("json") ? await resp.json() : null;
    } finally {
      clearTimeout(timer);
      if (signal) signal.removeEventListener("abort", onAbort);
    }
  };
}
```

视图层对特殊 `code` 的集中处理约定：

- `401`（任意 `unauthorized`/`invalid_credentials` 以外受保护接口的 401）：停止 SSE、清理本地令牌与内存状态、跳转登录页。
- `403` 且 `code === "password_change_required"`：停止普通数据请求循环，跳转改密页。
- `403` 且 `code === "forbidden"`：提示当前跨源预检/访问被拒绝（若是正常业务请求返回，检查请求头与 CORS 配置）。
- `429` 且 `code === "rate_limited"`：读取 `err.retryAfter`，倒计时禁用登录按钮，至少等待该秒数后才允许重试。
- `409` 且 `code === "config_conflict"`：**不要重新 `fillForm` 覆盖用户正在编辑的输入**；重新 `GET /config` 取得最新 `revision` 与服务端值，标记冲突字段供用户对比，用户确认合并后使用新 `base_revision` 重新提交。
- `409` 且 `code === "benchmark_running"`：提示“测速进行中，请稍后操作”，通过任务快照/`benchmark-*` 事件跟踪进度。

---

## 4. 认证生命周期、改密轮换与浏览器安全

### 4.1 认证模型

- 密码使用 **argon2id** 校验（配置中只存 `password_hash`）；令牌为 **HS256 JWT**，默认有效期由 `web.token_ttl_hours` 决定（默认 `24` 小时，即 `expires_in = 86400` 秒）。
- `token_ttl_hours` 只影响**新签发**的令牌（已签发令牌仍按原 `exp` 处理）；修改它需编辑配置文件并重启进程生效。
- `web.username` 只能通过配置文件修改，进程启动生效，**不提供通过 API 修改用户名的端点**。
- 首次初始化认证时，服务端生成随机初始密码并打印到进程控制台标准错误流（stderr，仅显示一次，不进入内存日志缓冲或 SSE 事件），同时将 `web.must_change_password` 置为 `true`（主文档 10.2 所称“标准输出”即指控制台启动输出；通过 systemd 部署时用 `journalctl` 查看）。
- 登录响应 `LoginResult` 字段固定为：`{ token, username, must_change_password, expires_in }`（`expires_in` 为整数秒，最小 1）。
- 当 `must_change_password === true` 时，令牌 claim 标记 `pwd=true`，服务端中间件只放行 `PUT /api/v1/auth/password`；访问其他任何受保护接口返回 403 `password_change_required`。

### 4.2 改密与 JWT 密钥轮换流程

请求体仅含一个必填字段 `new_password`（拒绝未知字段）：

- 按传入**原字符串**校验（服务端**不做首尾空白 trim**）：长度 **8–128 个字符**；**不能为纯 ASCII 数字**（如 `"12345678"` 返回 400 `validation_failed`）。长度计数与纯数字判断都基于传入原串——首尾空格也会计入长度，因此不要把密码偷偷 `.trim()` 后再判断或传输。
- 允许普通令牌与待改密令牌调用，不要求单独的旧密码字段（因为调用者必须已持有有效 JWT）。

服务端原子顺序：

1. 校验新密码复杂度，计算新 argon2id 散列，生成新的随机 `jwt_secret`。
2. 通过全局统一持久化入口（**共享同一配置文件锁**，因此不会覆盖并发的业务配置写入，也不会丢失业务 `revision`）原子保存新 `password_hash`、新 `jwt_secret` 与 `must_change_password = false` 到 `[web]`。
3. 只有文件保存成功后，才同步更新认证器内存缓存中的密码散列与 JWT 密钥，清除登录失败限速记录，并签发新令牌。
4. 返回 `200 LoginResult`（其中 `must_change_password: false`，`token` 为使用新 `jwt_secret` 签发的令牌）。

对客户端的影响与约束：

- **所有旧令牌立即失效**，包括本次改密请求携带的旧令牌、其他浏览器标签页/其他设备持有的未过期令牌。继续使用旧令牌调用任何接口都会返回 `401 unauthorized`。
- 客户端收到 `200` 后必须**立即**用响应中的 `token` 替换 `localStorage` 中的旧令牌，随后用新令牌重建 SSE 连接（不要拿旧 SSE 连接硬撑）。
- 保存失败时返回 500（如 `config_save_failed`），运行中的旧密码散列与旧 JWT 密钥保持不变，旧令牌仍然有效，不会把用户锁在门外。
- 改密只修改 `[web]` 认证数据，**不递增业务配置 `revision`**，也**不发送业务 `config-changed` 事件**。

### 4.3 退出登录与服务端撤销边界（必读）

- 本期**不使用 Cookie**，因此不存在传统 CSRF Cookie 自动携带问题，也**不启用 Cookie 凭据模式**（跨源 `fetch` 保持默认 `credentials: "same-origin"`，不要设为 `"include"`）。
- 调用退出登录时，前端必须：
  1. 通过 `AbortController.abort()` **真正中断**正在读取的 SSE `fetch` 流（而不是只改一个布尔标志）；
  2. 删除 `localStorage` 中的令牌，清空内存中的配置/节点/状态快照与表单 dirty 状态；
  3. 显示登录页。重新登录时创建**全新的 SSE 连接管理器**。
- **退出登录只是本地行为，服务端不维护 JWT 黑名单、不主动撤销已签发令牌**。如果退出前令牌已被他人复制，在剩余 TTL 内它依然可用，直到自然过期或执行改密（轮换 `jwt_secret`）。这是本期明确的安全边界：高敏环境下怀疑令牌泄露时，应立即改密使所有令牌失效，并控制网络暴露面。

### 4.4 令牌存储、XSS 与 CSP

- Bearer 令牌保存在 `localStorage`；**严禁**将令牌放进 URL 查询参数、路径、日志、`console` 调试输出、错误上报或第三方统计中，**严禁**发送给 API Origin 以外的地址。
- 页面所有动态文本（日志 `message`、配置值、Problem `detail`、`UpdateInfo.notes`、Release 链接文本等）必须转义或使用 `textContent` / DOM 属性赋值，禁止直接拼进 `innerHTML`。
- `UpdateInfo.url` 跳转必须使用 `<a href="..." target="_blank" rel="noopener noreferrer">` 或用户手势触发的安全 `window.open(url, "_blank", "noopener,noreferrer")`（先校验 `https://github.com/` 等预期链接来源）。
- 严格 CSP 基线（部署示例见第 11 节）：

```text
default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self' https://api.example.com
```

  - 同源部署时 `connect-src 'self'` 即可；跨源部署时把 `https://api.example.com` 替换为实际 API Origin。
  - 不加载任何第三方脚本，不引入内联脚本（CSP `script-src 'self'` 下 `runtime-config.js` 必须作为外部文件加载）。
- 静态资源缓存：后端/网关对 `index.html` 和 `runtime-config.js` 应返回 `Cache-Control: no-store`，对未带内容哈希的 JS/CSS 返回 `Cache-Control: no-cache`（详见第 11 节）。

---

## 5. 业务配置：`ConfigView`、PUT/PATCH、`t5_auth` 三态与生效规则

### 5.1 `ConfigView` 脱敏边界

`GET /api/v1/config` 以及 PUT/PATCH `/config` 的 200 响应、`ResetResult.config` 都返回 `ConfigView`（定义见 `openapi.yaml` `#/components/schemas/ConfigView`），固定包含 **20 个字段**：

- **17 个普通可写字段**：`listen_host`、`listen_port`、`allow_lan`、`resolve_domain`、`auto_start`、`fake_host`、`max_conns`、`chain_enabled`、`chain_addr`、`egress_interface`、`connect_timeout_ms`、`tcp_nodelay`、`tunnel_pool`、`auto_reconnect`、`auto_switch`、`log_level`、`log_file`；
- **只读派生字段（3 个）**：`t5_auth_configured`（boolean，表示是否已配置 T5 凭证）、`revision`（integer，全局配置版本号，`>= 1`）、`configured_node`（string，格式 `"ip:port"`）。

`ConfigView` **永不包含**：

- `t5_auth`（只写秘密）、`password_hash`、`jwt_secret`、`web` 段任何内部配置、`config_path` 等服务端路径；
- `speed_url`、`speed_urls`（由 `GET /speed-urls` 返回）、`nodes`（由 `GET /nodes` 返回）；
- 废弃桌面字段：`autostart`、`autostart_connect`、`start_minimized`、`close_to_tray`、`floating`、`theme`。

上述只读字段（`t5_auth_configured`、`revision`、`configured_node`）、`speed_url`、`speed_urls`、`nodes`、`web` 以及任何未定义字段都**不能作为配置字段写入 PUT/PATCH `config`**（会返回 400 `validation_failed`）。`base_revision` 只能放在外层请求体，不能放进 `config` 对象。

节点写入唯一入口是 `PUT /api/v1/nodes/current`；测速链接读写唯一入口是 `/api/v1/speed-urls` 系列接口；`[web]` 段只允许编辑配置文件管理。

### 5.2 普通字段约束与生效方式矩阵

| 字段 | 类型与约束 | 生效方式 | 备注 |
|---|---|---|---|
| `listen_host` | string | 重启引擎 | SOCKS5 入站监听地址 |
| `listen_port` | integer，1–65535 | 重启引擎 | SOCKS5 入站端口 |
| `allow_lan` | boolean | 重启引擎 | **开启即允许局域网访问，SOCKS5 无入站认证**，UI 必须显著提示风险 |
| `resolve_domain` | string | 保存，下次解析使用；**不重启引擎** | `POST /nodes/resolve` 省略 `domain` 时使用它 |
| `auto_start` | boolean | 下次进程启动生效 | 新配置默认 `true`；`false` 时进程启动后只开控制面，等用户手动启动代理 |
| `fake_host` | string | 重启引擎 | 注入的伪 Host，空字符串表示不指定 |
| `max_conns` | integer，`>= 0` | 重启引擎 | `0` 表示不限并发连接数 |
| `chain_enabled` | boolean | 重启引擎 | 与 `chain_addr` **成组校验**：`chain_enabled=true` 但 `chain_addr` 非合法 `host:port` 等校验失败统一返回 400 `validation_failed`（即使核心内部类型为 `InvalidConfig` 也会收敛为该码） |
| `chain_addr` | string | 重启引擎 | Chain 一级代理地址；`chain_enabled=false` 时 `EngineStatus.chain_addr` 归一为空字符串（直连） |
| `egress_interface` | string | 重启引擎 | `""` = 自动物理网卡；`"system"` = 系统路由（无网卡绑定权限时使用，但流量可能经过 TUN/VPN）；其他值为指定网卡名 |
| `connect_timeout_ms` | integer，`>= 0` | 重启引擎 | 连接超时（毫秒） |
| `tcp_nodelay` | boolean | 重启引擎 | TCP_NODELAY 开关 |
| `tunnel_pool` | boolean | 重启引擎 | 隧道池开关 |
| `auto_reconnect` | boolean | 重启引擎 | 自动重连开关 |
| `auto_switch` | boolean | 重启引擎 | 连续失败自动故障切换开关（仅改运行中 `effective_node`） |
| `log_level` | string，小写枚举 `trace`/`debug`/`info`/`warn`/`error` | **立即更新日志过滤器，不重启引擎** | 注意与 `LogLine.level`（大写）区分 |
| `log_file` | string | **立即切换，不重启引擎** | 空字符串表示关闭日志文件输出 |
| `t5_auth`（仅请求） | string 或 `null`（特殊三态） | 替换或清除均**重启引擎**并进入统一回滚流程 | 任何响应都不回传原值 |

### 5.3 PUT 与 PATCH 差异及 `t5_auth` 三态

所有配置写请求外层结构固定为（拒绝未知字段）：

```json
{
  "base_revision": 7,
  "config": { }
}
```

| 规则 | `PUT /api/v1/config` | `PATCH /api/v1/config` |
|---|---|---|
| 普通可写字段（上表 17 个） | **17 个全部必填**，缺少任意一个（例如只漏了 `log_file`）返回 400 `validation_failed`；未列出的字段不会被保留为“旧值”语义，而是直接报错 | 只更新 `config` 中出现的字段；缺省表示保持原值；`config: {}` 可解析（建议无改动不发送） |
| `t5_auth` 缺省（键不存在） | 保持不变（`t5_auth` 是 PUT 唯一允许缺省的配置项） | 保持不变 |
| `t5_auth: "<非空白字符串>"` | 替换为新凭证 | 替换为新凭证 |
| `t5_auth: null` | 清除已配置的凭证（`t5_auth_configured` 变为 `false`） | 清除已配置的凭证 |
| `t5_auth: ""` 或纯空白字符串 | **400 校验错误**：空凭证应显式用 `null` 清除 | **400 校验错误**：同上 |
| 其他任意字段为 `null` | 400 `validation_failed` | 400 `validation_failed` |
| 未知/只读字段（如 `speed_urls`、`nodes`、`configured_node`） | 400 `validation_failed` | 400 `validation_failed` |
| `base_revision` 不等于当前 `revision` | 409 `config_conflict`，不写入任何内容 | 409 `config_conflict`，不写入任何内容 |

推荐前端编辑流程（脏表单保护）：

1. 拉取 `GET /config` 保存服务端快照，记录本地已见 `revision`。
2. 用户在表单中修改字段时记录 `dirtyFields`；收到 `config-changed` 事件时只把非 dirty 字段刷新到表单，dirty 字段保留用户输入。
3. 保存时通常用 **PATCH** 只提交 `{ [dirtyKey]: draft[key], ... }`（`t5_auth` 只有用户显式输入新凭证或点击“清除凭证”时才放入 `t5_auth` 键，切勿每次把脱敏状态误传成字符串 `"***"`）。只有确实要全量替换且已收集齐全部 17 个普通字段时才用 PUT。
4. 若收到 409 `config_conflict`，保留草稿并重新拉取服务端 `ConfigView` 供对比合并。

### 5.4 全局 `revision`、持久化串行化与失败回滚

- 全局版本号持久化在配置文件的顶层 `config_revision` 字段中，新配置/首次迁移从 `1` 开始，单调递增，进程重启后**绝不重置或复用旧版本**。
- 以下响应中的 `revision` 都是**同一个全局版本**：`ConfigView`、`NodeList`（含 `ResolveResult.nodes`）、`SpeedUrlList`、`NodeSelection`。
- `PUT/PATCH /config` 的“读当前值 -> 检查 `base_revision` 与测速冲突 -> 构造候选并校验 -> 备份旧状态 -> 原子写文件 -> 应用变更/按原运行状态重启引擎 -> 提交内存并发布事件”全过程在 Controller **同一个异步持久化锁临界区**内串行执行。认证改密写 `[web]` 也共享该文件锁（但不改 `revision`）。
- 字段要求重启引擎时，若原引擎处于停止状态则应用后仍保持停止；若原引擎运行中则停止旧引擎、保存文件、应用日志变更并启动候选引擎。任何一步失败都会恢复旧配置、旧版本、旧日志配置与旧引擎并返回错误（500 `config_save_failed` / `apply_config_failed`）；回滚本身也失败时返回 **500 `rollback_failed`**，并在 `GET /status` 的 `engine.last_error` 中暴露诊断信息。

`revision` 与事件关系总表：

| 操作 | 是否递增 `revision` | 成功后对外事件 |
|---|---|---|
| `PUT` / `PATCH /config` 成功 | 是（原子 +1） | `config-changed`（`revision` 为新值，`changed_fields` 为实际变更字段） |
| 手动选节点 `PUT /nodes/current`、批量测速后自动选优成功提交 | 是 | `config-changed` + `status-changed` |
| 非空节点解析并合并成功 | 是 | `nodes-changed`（含新 `revision`） |
| 解析成功但 0 条可用记录 | **否**，不保存、不合并、不清空已有节点/测速结果 | 无 `nodes-changed`；仅返回 200 `ResolveResult` |
| 单节点/批量每个节点结果持久化成功 | 是（每个节点结果一次 +1） | `node-updated` + `benchmark-progress`（携带该次持久化后的 `revision`） |
| 选择（`PUT /speed-urls/current`）或删除测速链接（`DELETE /speed-urls`） | 是 | `config-changed`（`changed_fields` 可含 `speed_url` / `speed_urls`） |
| `POST /system/reset` 成功 | 是 | `config-changed` + `nodes-changed` + `status-changed` |
| 自动故障切换（`auto_switch`） | **否**，不写磁盘 | `status-changed`（只更新 `effective_node`） |
| 改密或 `[web]` 内部认证数据变更 | **否**，但共用持久化文件锁 | 不发送业务配置事件 |
| 清空日志 `DELETE /logs`、统计推送、更新检查 `GET /update`、启动/停止引擎本身 | **否**（启停引擎本身不写配置） | 启停引擎发 `status-changed`；清日志/统计/更新检查不发业务配置事件 |

**`changed_fields` 与测速链接联动规则**：虽然 `speed_url`/`speed_urls` 不在 `ConfigView` 里，但修改/删除测速链接或系统重置发布的 `config-changed` 事件中，`changed_fields` 可以包含 `"speed_url"` 或 `"speed_urls"`（也可能是保守超集字段列表）。客户端看到 `changed_fields` 含这两项时，**必须同时刷新（拉取）`GET /api/v1/speed-urls`**，不能只在 `/config` 响应里找它们。

---

## 6. 节点、测速、测速链接、重置与更新检查语义

### 6.1 节点双状态与幂等启停

- `configured_node`：持久化在配置里的节点（由内部 `current_node`/`upstream` 派生），进程重启后使用。格式恒为 **`"ip:port"`**（IPv4 如 `"1.2.3.4:443"`，IPv6 带方括号如 `"[2001:db8::1]:443"`）。
- `effective_node`：类型 **`string | null`**。引擎当前实际使用的节点；**引擎停止时恒为 `null`**。自动故障切换只修改它，不修改 `configured_node`、不写磁盘、不递增 `revision`，并立即发布 `status-changed`。
- `PUT /api/v1/nodes/current`：请求体 `{ "ip": "1.2.3.4", "port": 443 }`（`port` 可省略，默认 `443`）。目标必须在节点库中，否则 404 `node_not_found`。引擎运行时更新 `configured_node` 并热切换 `effective_node`；引擎停止时只持久化 `configured_node`，`effective_node` 保持 `null`，下次启动生效。返回 `NodeSelection`（含最新 `engine` 与递增后的 `revision`）。
- `POST /proxy/start`、`POST /proxy/stop` **无需请求体且幂等**：已在运行再调 start 直接返回当前 `EngineStatus`；已停止再调 stop 直接返回停止状态。用户主动停止引擎**不影响** `/readyz`。

### 6.2 节点解析

`POST /api/v1/nodes/resolve` 请求体 `{ "domain": "cloudnproxy.baidu.com" }` 或 `{}`（`domain` 省略时使用配置的 `resolve_domain`；显式传 `domain: null` 属于校验错误）：

- 所有解析来源均失败：502 `resolve_failed` 或 `upstream_failed`（主文档 5.2 中二者均属 502 外部失败码，客户端按 502 处理即可）；解析上游超时：504 `upstream_timeout`。
- 解析成功但 0 条可用记录：返回 **200** `ResolveResult`，其中 `resolved_count = 0`、`resolved_items = []`、`nodes` 为当前节点库快照；**不合并、不写文件、不清空已有节点或历史测速结果，`revision` 不变**。
- 非空结果：在持久化临界区内合并保存并递增 `revision`。返回的 `ResolveResult` 中：
  - `resolved_items`：仅为**本次解析得到**的节点列表（合并前口径）；
  - `resolved_count`：等于 `resolved_items.length`；
  - `nodes`：合并后的**最新完整节点库快照**（`NodeList`，含最新 `revision`）。
  - 保存失败返回 500 `config_save_failed`，不发布成功事件。
- 测速运行中调用返回 409 `benchmark_running`；系统重置会等待正在持锁执行的解析结束，并通过内存代际 `data_generation` 阻止旧代际异步结果在重置后落盘。

### 6.3 测速任务模型与批量接口

- 单节点（`POST /nodes/benchmark`）与批量（`POST /benchmark-runs`）**共享同一互斥锁**：同一时刻最多一个任务运行。单节点任务在开始时同样登记一个 `BenchmarkRun`（`kind="single"`、`total=1`、`only_missing=null`、`auto_pick=false`），并通过 `/status` 的 `active_benchmark_id` 暴露。
- 批量创建请求体必须显式给出两个布尔值（不接受字符串/数字真值，前端严禁把 `MouseEvent` 直接作为参数传给创建函数）：

```json
{ "only_missing": false, "auto_pick": false }
```

- 批量受理成功返回 **HTTP 202**、响应头 `Location: /api/v1/benchmark-runs/<uuid>`，响应体为初始 `BenchmarkRun`（`status: "running"`）。之后异步执行；**本期不提供取消端点**。
- `auto_pick=true` 时，全部节点测速完成后自动选优通过内部共享持久化函数提交选中节点（持久化节点并递增 `revision`，发 `config-changed` 与 `status-changed`）。自动选优成功提交后才写入 `status="completed"` 和 `finished_at`、释放测速互斥并发送 `benchmark-done`；若结果持久化或自动选优提交失败，立即停止后续节点，写入 `error`/`finished_at`、将任务 `status` 置为 `"failed"` 并发送 `benchmark-done`，不会为未持久化的结果发送 `node-updated`/`benchmark-progress` 成功事件。
- 测速任务**只保存在内存**，且只保留当前或最近一次任务：
  - `GET /benchmark-runs/latest` 在无任务记录时返回 404 `benchmark_not_found`；
  - `GET /benchmark-runs/{run_id}` 在任务 ID 不存在、已被后续新任务取代或进程重启后返回 404 `benchmark_not_found`；
  - 节点已持久化的测速结果（`latency_ms`/`speed_mbps`/`measured_at` 等）仍以 `GET /nodes` 为准，进程重启不会丢已落盘的节点结果。
- `BenchmarkRun` 关键字段口径：
  - `kind`：`"single"` 或 `"batch"`；
  - `status`：`"running"` / `"completed"` / `"failed"`（`"failed"` 仅用于任务自身异常或持久化/自动选优失败）；
  - `total`（单节点恒为 1）、`completed`、`succeeded`、`failed` 计数；
  - `current_ip` / `current_port`：当前或目标节点，无则显式 `null`；
  - `result`：已完成且未因保存失败的单节点任务携带 `BenchResult`；批量任务或未完成单节点任务为 `null`；
  - `started_at`（RFC 3339 UTC 非空）、`finished_at`（未结束为 `null`）、`error`（正常完成含部分节点测速失败时为 `null`）。
- 客户端断连（关闭页面、取消 `fetch`）**不会取消服务端正在运行的单节点或批量任务**；重新打开页面后应通过 `/status` 的 `active_benchmark_id`、`/benchmark-runs/latest` 与 SSE 恢复按钮状态和进度。

### 6.4 测速链接 `/speed-urls`

`SpeedUrlList` 结构固定为 `{ "current": string, "items": string[], "revision": integer }`：

- `items` **恒非空**（`minItems: 1`），`current` **恒为非空 string** 且属于 `items`（无 null 状态）。
- `PUT /api/v1/speed-urls/current`：**请求体固定为 `{ "url": "https://example.com/100mb.bin" }`**（仅 `url` 一个字段，必填，未知字段拒绝）。`url` 必须以 `http://` 或 `https://` 开头、长度按 **Unicode 字符数**（code points 数，非 UTF-8 字节数）计 `1–2048` 且不含空白字符，否则返回 400 `invalid_speed_url`。长度上限与 PUT/DELETE 统一按字符数描述，不引入首尾空白 trim 造成的计算差异。若 `url` 已在候选列表则设为当前项，不在则添加到候选列表并设为当前项；提交成功递增 `revision`，返回最新 `SpeedUrlList` 并发布 `config-changed`。
- `DELETE /api/v1/speed-urls?url=<urlencoded>`：查询参数 `url` **必填**、长度按 **Unicode 字符数**计不超过 2048（与 PUT 统一按字符数口径，非字节数、不计首尾空白裁剪差异）且必须标准百分号编码（例如 `https%3A%2F%2Fexample.com%2F100mb.bin`）。规则：
  - `url` 不在 `items` 中 -> **404 `speed_url_not_found`**；
  - 删除最后一项（导致 `items` 为空）-> **400 `validation_failed`**，列表保持不变；
  - 删除的是当前项 -> `current` 回退为删除后列表的**首项**；删除非当前项 -> `current` 不变；
  - 成功删除递增 `revision` 并返回最新 `SpeedUrlList`，发布 `config-changed`（`changed_fields` 含 `speed_url`/`speed_urls`）。
- 测速运行期间修改或删除测速链接返回 409 `benchmark_running`。

### 6.5 系统重置 `POST /system/reset`

请求体必须为 `{ "confirmation": "RESET" }`（严格等于大写 `"RESET"`，否则 400 `validation_failed`）。

行为契约（主文档 4.5 节）：

1. 获取全局持久化锁；测速运行中立即返回 409 `benchmark_running`；正在执行的节点解析先等其持锁操作结束。
2. 构造完整终态候选：`Config::default()` 的全部业务字段（`nodes=[]`，`upstream`/`current_node`/`speed_url`/`speed_urls` 恢复默认）+ **完整原 `[web]` 段** + 新 `revision`。配置文件**不删除**。
3. **只进行一次原子写入**。写入成功前不停止引擎、不清空内存、不改变节点或日志；写入失败返回 500，运行状态与当前配置完全不变。
4. 写入成功后仅把同一个候选对象提交为内存配置，再停止引擎并清空内存日志（不执行第二次节点清理或第二次保存），保证磁盘与内存一致。
5. **`[web]` 完整保留**：`enabled`、`listen`、`username`、`password_hash`、`jwt_secret`、`must_change_password`、`token_ttl_hours`、`cors_origins`、`serve_static`、`static_dir`、`trusted_proxies` 全部不变，**当前登录令牌与认证器继续可用**。
6. `revision` 递增（全局单调），Controller 内存代际 `data_generation`（启动为 1，不持久化）递增，使在途旧异步任务在落盘前比对代际失败并丢弃结果。
7. 成功后引擎保持停止（下次进程启动是否自启按默认 `auto_start=true`），返回 `200 ResetResult`（`{ config: ConfigView, engine: EngineStatus }`），并发布 `config-changed`、`nodes-changed`、`status-changed`。前端收到后应对 `/config`、`/nodes`、`/speed-urls`、`/status` 做全量快照对齐。

### 6.6 更新检查 `GET /update`

- 向 GitHub Releases API 查询最新版本并与当前程序版本比较，**只查询，不下载、不安装、不执行更新**，不修改本地业务配置也不递增 `revision`。
- 服务端对查询结果做短期缓存以避免触发 GitHub API 限流；缓存有效期内重复调用不会每次都请求 GitHub。
- 返回 `UpdateInfo`：`has_update`、`current`、`latest`（如 `v0.3.0`）、`url`、`published_at`（无发布时间为 `null`）、`notes`（Markdown 原文，可能为空串，前端展示必须转义或使用纯文本节点）。

---

## 7. `curl` 示例（覆盖全部端点）

以下示例使用 bash 变量（Windows PowerShell 用户可将 `$BASE` 替换为实际字符串并去掉行尾反斜杠，或改用 `curl.exe`）：

```bash
# 同源模式（t5d 默认监听 127.0.0.1:10110）
ORIGIN="http://127.0.0.1:10110"
BASE="$ORIGIN/api/v1"

# 1. 公开探针（注意不在 /api/v1 下）
curl -i "$ORIGIN/healthz"
curl -i "$ORIGIN/readyz"

# 2. 公开认证状态与登录
curl -s "$BASE/auth/state"
curl -i -X POST "$BASE/auth/login" \
  -H "Content-Type: application/json" \
  -d '{"username":"admin","password":"<初始或当前密码>"}'
# 响应示例：{"token":"<JWT>","username":"admin","must_change_password":false,"expires_in":86400}
# 若 must_change_password=true，下面接口只有改密接口能先用：
TOKEN="<上一步返回的 JWT>"
AUTH=(-H "Authorization: Bearer $TOKEN")

# 3. 修改密码（允许待改密令牌；成功后 TOKEN 变量必须换成新 token，旧 token 已失效）
curl -i -X PUT "$BASE/auth/password" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"new_password":"NewPassw0rd!2026"}'
TOKEN="<改密返回的新 JWT>"; AUTH=(-H "Authorization: Bearer $TOKEN")

# 4. 聚合状态（末尾示例演示对已存在路径使用不支持的方法返回 405 method_not_allowed）
curl -s "$BASE/status" "${AUTH[@]}"
curl -i -X DELETE "$BASE/status" "${AUTH[@]}"

# 5. 配置读取 / PATCH 部分更新 / PUT 全量更新
curl -s "$BASE/config" "${AUTH[@]}"
# PATCH：只提交要改的字段 + 当前 revision；t5_auth 不传则保持原值
curl -i -X PATCH "$BASE/config" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"base_revision":7,"config":{"log_level":"debug","egress_interface":"system"}}'
# PATCH 设置 t5_auth（非空字符串）：
curl -i -X PATCH "$BASE/config" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"base_revision":8,"config":{"t5_auth":"new-t5-credential"}}'
# PATCH 清除 t5_auth（显式 null，是唯一允许 null 的字段）：
curl -i -X PATCH "$BASE/config" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"base_revision":9,"config":{"t5_auth":null}}'

# PUT：17 个普通字段全部必填（t5_auth 可省略表示不变）；先从上一次 GET /config 复制非只读字段
curl -i -X PUT "$BASE/config" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{
    "base_revision": 10,
    "config": {
      "listen_host": "127.0.0.1", "listen_port": 10801, "allow_lan": false,
      "resolve_domain": "cloudnproxy.baidu.com", "auto_start": true, "fake_host": "",
      "max_conns": 512, "chain_enabled": false, "chain_addr": "",
      "egress_interface": "", "connect_timeout_ms": 10000, "tcp_nodelay": true,
      "tunnel_pool": true, "auto_reconnect": true, "auto_switch": true,
      "log_level": "info", "log_file": ""
    }
  }'

# 6. 幂等启停代理（无请求体）
curl -i -X POST "$BASE/proxy/start" "${AUTH[@]}"
curl -i -X POST "$BASE/proxy/stop" "${AUTH[@]}"

# 7. 节点列表、解析、选择当前节点
curl -s "$BASE/nodes" "${AUTH[@]}"
curl -i -X POST "$BASE/nodes/resolve" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{}'
curl -i -X POST "$BASE/nodes/resolve" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"domain":"cloudnproxy.baidu.com"}'
curl -i -X PUT "$BASE/nodes/current" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"ip":"1.2.3.4","port":443}'

# 8. 单节点同步测速（200 也可能 status="failed"）与批量异步测速
curl -i -X POST "$BASE/nodes/benchmark" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"ip":"1.2.3.4"}'   # port 省略默认 443
curl -i -X POST "$BASE/benchmark-runs" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"only_missing":true,"auto_pick":false}'
curl -s -D - "$BASE/benchmark-runs/latest" "${AUTH[@]}" -o /dev/null  # 查看 Location/状态
curl -s "$BASE/benchmark-runs/latest" "${AUTH[@]}"
curl -s "$BASE/benchmark-runs/3f2504e0-4f89-11d3-9a0c-0305e82c3301" "${AUTH[@]}"

# 9. 测速链接：查询、选择/添加（PUT body 为 {url:string}）、删除（url 百分号编码）
curl -s "$BASE/speed-urls" "${AUTH[@]}"
curl -i -X PUT "$BASE/speed-urls/current" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"url":"https://example.com/100mb.bin"}'
curl -i -X DELETE "$BASE/speed-urls?url=https%3A%2F%2Fexample.com%2F100mb.bin" "${AUTH[@]}"

# 10. 网卡枚举
curl -s "$BASE/interfaces" "${AUTH[@]}"

# 11. 日志查询（level 大小写不敏感：info / Info / INFO 等价）与清空（204 空体）
curl -s -G "$BASE/logs" "${AUTH[@]}" \
  --data-urlencode "limit=200" \
  --data-urlencode "level=info" \
  --data-urlencode "q=timeout"
curl -i -X DELETE "$BASE/logs" "${AUTH[@]}"

# 12. 检查更新（只查询，不安装）
curl -s "$BASE/update" "${AUTH[@]}"

# 13. 系统重置（保留 [web] 与当前登录令牌，业务恢复默认并停止引擎）
curl -i -X POST "$BASE/system/reset" \
  "${AUTH[@]}" -H "Content-Type: application/json" \
  -d '{"confirmation":"RESET"}'

# 14. SSE 流（必须带 Authorization；不要用 EventSource）
curl -N -H "Accept: text/event-stream" "$BASE/events" "${AUTH[@]}"

# 15. CORS 预检示例（Origin 必须在 web.cors_origins 中）
curl -i -X OPTIONS "$BASE/config" \
  -H "Origin: https://console.example.com" \
  -H "Access-Control-Request-Method: PATCH" \
  -H "Access-Control-Request-Headers: authorization,content-type"
# 允许的预检返回 204，并带 Access-Control-Allow-Origin: https://console.example.com 等头；
# 被拒绝的预检（如 Origin 合法但请求不允许的方法/头）可返回 403 application/problem+json，code="forbidden"。

# 16. 429 限速响应示例（必带 Retry-After 头）
# HTTP/1.1 429 Too Many Requests
# content-type: application/problem+json
# retry-after: 60
# {"type":"urn:cloudnproxy:error:rate-limited","title":"请求过于频繁","status":429,"detail":"尝试次数过多，请 60 秒后再试","code":"rate_limited"}
```

---

## 8. SSE 实时事件流与可恢复快照同步

### 8.1 连接与帧格式

- 端点：`GET {api_base_url}/events`（同源默认 `/api/v1/events`）。
- 必需请求头：`Authorization: Bearer <token>`；建议显式带 `Accept: text/event-stream`。
- **浏览器端禁止使用原生 `EventSource`**：原生 `EventSource` 无法设置 `Authorization` 自定义头。固定使用 **`fetch` + `response.body.getReader()`（`ReadableStream`）**。严禁把令牌拼到 URL 查询参数中（`?token=...` 不支持也不允许）。
- **鉴权在建流之前完成**：如果令牌无效或处于待改密状态，返回的是 `401`/`403` `application/problem+json`，不是流。因此客户端读取流之前**必须先检查 `response.status` 与 `Content-Type` 是否包含 `text/event-stream`**。
- 帧格式：
  - 业务帧只使用 `data:` 字段（不使用 SSE `event:` 字段、不发 `id:`，事件名在 JSON 的 `type` 字段中），帧之间以空行分隔：
    ```text
    data: {"type":"config-changed","payload":{"revision":9,"changed_fields":["listen_port","speed_url"]}}

    ```
  - 每 **15 秒**服务端发送一次 SSE 注释行 `: keepalive`（无 `data:` 字段），用于维持连接活跃；客户端解析时遇到以 `:` 开头的行直接忽略，不触发业务回调，也不重置为有效事件帧。
- 反向代理必须关闭缓冲并将读取超时设为明显大于 15 秒（推荐 3600s，见第 11 节 nginx 示例）。
- 本期**不提供事件持久化、服务端事件重放或 `Last-Event-ID` 断点恢复**；不要在重连请求里依赖 `Last-Event-ID` 补发丢失的业务状态。
- 服务端核心事件广播有界队列（容量 1024），若某客户端转发落后触发 broadcast `Lagged`，服务端**先发一帧 `resync-required`**（`{"reason":"lagged"}`），再继续推送后续事件；不会静默丢帧让客户端误以为状态完整。
- 进程优雅退出（SIGTERM/SIGINT）时服务端主动结束 SSE 流。客户端读到 EOF 视为普通断线，按指数退避重连。

### 8.2 事件清单与 `payload`（含 `revision` 分布）

所有业务帧解码后的 JSON 对象信封 Schema 为 `openapi.yaml` 中的 `components.schemas.SseEvent`（`oneOf` + `discriminator: type`），每个信封的 `required` 均为 `["type", "payload"]`。`openapi.yaml` 的 `x-sse-events` 扩展直接映射了每种 `type` 对应的 **payload Schema**。

| `type` | `payload` Schema（`openapi.yaml`） | 是否携带 `revision` | 关键字段与说明 | 客户端处理 |
|---|---|---|---|---|
| `stats` | `StatsTick` | 否 | `up_bytes, down_bytes, conns, sessions, up_bytes_per_second, down_bytes_per_second` | 只保留最新一帧更新实时图；`*_bytes_per_second` 是**上一秒增量速率**，不是累计值；不参与稳定快照循环 |
| `log` | `LogLine` | 否 | `timestamp`（RFC 3339 UTC）、`level`（**大写** `TRACE/DEBUG/INFO/WARN/ERROR`）、`message` | 追加到日志视图，按 `timestamp + level + message` 去重（防止快照与事件重叠重复显示） |
| `benchmark-started` | `BenchmarkRun` | 否（`BenchmarkRun` 本身无 `revision`） | 新登记任务快照（`run_id`, `kind`, `status="running"` 等） | 建立/替换当前任务视图，标记任务快照脏（可触发对齐或采用该运行态快照并续订进度） |
| `benchmark-node-started` | `BenchmarkNodeStartedPayload` | 否 | `run_id, index, total, ip, port` | 高亮当前正在测速的 `ip:port` 行，更新进度分母 |
| `benchmark-progress` | `BenchmarkProgressPayload` | **是** | `run_id, index, total, ip, port, result: BenchResult, revision` | **仅在节点结果持久化成功后发送**；递增 `revision` 并更新本地已知 `revision`、节点进度与任务计数；触发 `nodes` 序号递增/合并（见 8.5） |
| `benchmark-done` | `BenchmarkRun` | 否 | 终态任务快照（`status` 为 `completed` 或 `failed`） | **结束不等于成功**：检查 `status` 与 `error`；完成后重新拉取任务快照（`latest`/`{run_id}`）与 `/nodes` 对齐 |
| `nodes-changed` | `NodesChangedPayload` | **是** | `{ items: Node[], revision }`；注意**不含** `configured_node`/`effective_node` | 替换节点列表 `items`（按 `ip+port` 作为键），同时使节点/配置快照按序对齐 |
| `node-updated` | `NodeUpdatedPayload` | **是** | `{ node: Node, revision }`（完整节点身份，携带 `ip`/`port`） | 在本地节点数组中按 **`ip + port`** 精确替换匹配项；若本地不存在该 `ip+port` 可插入或触发 `/nodes` 刷新；推进已知 `revision` |
| `status-changed` | `EngineStatus` | 否 | `running, listen_addr, configured_node, effective_node, chain_addr, tunnel_pool_size, last_error` | 立即更新引擎状态显示（覆盖启停与自动故障切换导致的 `effective_node` 变化），并将 `status` 快照标记 dirty/失效以补齐 `active_benchmark_id` 等聚合字段 |
| `config-changed` | `ConfigChangedPayload` | **是** | `{ revision, changed_fields: string[] }` | 仅自动更新**非 dirty** 的表单字段；脏表单不得被覆盖；`changed_fields` 含 `speed_url`/`speed_urls` 时必须使 `speed-urls` 失效并刷新 `/speed-urls` |
| `resync-required` | `ResyncRequiredPayload` | 否 | `{ reason: "lagged" }`（`reason` 枚举仅 `lagged`） | 立即执行**完整快照对齐**（见 8.5） |

部分典型帧示例：

```text
data: {"type":"stats","payload":{"up_bytes":10240,"down_bytes":204800,"conns":3,"sessions":15,"up_bytes_per_second":1024,"down_bytes_per_second":40960}}

data: {"type":"log","payload":{"timestamp":"2026-12-25T08:00:01Z","level":"WARN","message":"upstream timeout, retrying"}}

data: {"type":"benchmark-progress","payload":{"run_id":"3f2504e0-4f89-11d3-9a0c-0305e82c3301","index":2,"total":10,"ip":"1.2.3.4","port":443,"result":{"status":"success","latency_ms":85,"speed_mbps":123.4,"bytes":10485760,"duration_ms":680,"url":"https://example.com/100mb.bin","region":"HK","entry_isp":"Example","exit_ip":"1.2.3.4","exit_region":"HK","exit_isp":"Example","exit_asn":"AS1","error":null},"revision":15}}

data: {"type":"node-updated","payload":{"node":{"ip":"1.2.3.4","port":443,"region":"HK","entry_isp":"Example","exit_ip":"1.2.3.4","exit_region":"HK","exit_isp":"Example","exit_asn":"AS1","latency_ms":85,"speed_mbps":123.4,"measured_at":"2026-12-25T08:00:05Z"},"revision":15}}

data: {"type":"config-changed","payload":{"revision":16,"changed_fields":["speed_url"]}}

data: {"type":"resync-required","payload":{"reason":"lagged"}}

: keepalive
```

`benchmark-done` 的业务失败示例（HTTP 流正常，但任务 `status` 为 `failed`）：

```text
data: {"type":"benchmark-done","payload":{"run_id":"3f2504e0-4f89-11d3-9a0c-0305e82c3301","kind":"batch","status":"failed","total":10,"completed":3,"succeeded":3,"failed":0,"current_ip":null,"current_port":null,"only_missing":false,"auto_pick":true,"result":null,"started_at":"2026-12-25T08:00:00Z","finished_at":"2026-12-25T08:01:02Z","error":"config_save_failed"}}

```

### 8.3 `fetch` + `ReadableStream` SSE 客户端完整实现

以下代码同时演示了：正确解析跨 chunk 边界与 `\r\n` 的 SSE 帧、多行 `data:` 拼接、忽略 `: keepalive` 注释、鉴权失败优先于流读取、真正的 `AbortController` 取消、1/2/4/8/15/30 秒封顶指数退避加随机抖动、单实例单连接约束，以及每次建连后的全量快照对齐钩子。

```js
export class EventStreamManager {
  /**
   * @param {{
   *   baseUrl: string,                     // 规范化后的 /api/v1 基地址
   *   getToken: () => string | null,
   *   onEvent: (type: string, payload: any) => void,
   *   onSnapshotSync: (signal: AbortSignal) => Promise<void>,
   *   onUnauthorized: () => void,          // 401：清令牌并回登录页
   *   onPasswordChangeRequired: () => void // 403 password_change_required：跳改密页
   * }} opts
   */
  constructor(opts) {
    this.opts = opts;
    this.abortController = null;
    this.reconnectTimer = null;
    this.attempt = 0;
    this.stopped = false;
    this.generation = 0; // 每次新连接代际递增，旧连接回调不得污染新状态
    this.boundUnload = () => this.stop();
    window.addEventListener("beforeunload", this.boundUnload);
    // 注意：页面隐藏（visibilitychange hidden）不强制断开 SSE。
  }

  start() {
    this.stopInternal(false);
    this.stopped = false;
    this.attempt = 0;
    window.addEventListener("beforeunload", this.boundUnload);
    void this.connectOnce();
  }

  stop() {
    this.stopInternal(true);
  }

  stopInternal(removeListener) {
    this.stopped = true;
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.abortController) {
      this.abortController.abort();
      this.abortController = null;
    }
    this.generation++;
    if (removeListener) window.removeEventListener("beforeunload", this.boundUnload);
  }

  scheduleReconnect() {
    if (this.stopped) return;
    const baseSeconds = [1, 2, 4, 8, 15, 30][Math.min(this.attempt, 5)];
    this.attempt += 1;
    // ±20% 随机抖动，避免多标签页同时重连打爆后端
    const jitter = 0.8 + Math.random() * 0.4;
    const delayMs = Math.round(baseSeconds * jitter * 1000);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      void this.connectOnce();
    }, delayMs);
  }

  async connectOnce() {
    if (this.stopped) return;
    // 每个管理器同一时刻最多一个活跃连接
    if (this.abortController) this.abortController.abort();
    const ac = new AbortController();
    this.abortController = ac;
    const gen = ++this.generation;

    const token = this.opts.getToken();
    if (!token) {
      this.stopped = true;
      this.opts.onUnauthorized();
      return;
    }

    let response;
    try {
      response = await fetch(`${this.opts.baseUrl}/events`, {
        method: "GET",
        headers: { Authorization: `Bearer ${token}`, Accept: "text/event-stream" },
        cache: "no-store",
        signal: ac.signal
      });
    } catch (err) {
      if (ac.signal.aborted || this.stopped) return;
      this.scheduleReconnect(); // 网络错误/连接被拒（含服务端未启动或重启中）
      return;
    }

    const contentType = response.headers.get("content-type") || "";
    if (response.status === 401) {
      this.stop();
      this.opts.onUnauthorized();
      return;
    }
    if (response.status === 403) {
      let code = "";
      try { code = (await response.json())?.code || ""; } catch { /* 忽略 */ }
      if (this.stopped || gen !== this.generation) return;
      if (code === "password_change_required") {
        this.stop();
        this.opts.onPasswordChangeRequired();
      } else {
        // 其他 403（如不允许的访问）不盲目高频重试，按封顶退避重试或提示
        this.scheduleReconnect();
      }
      return;
    }
    if (!response.ok || !contentType.includes("text/event-stream") || !response.body) {
      this.scheduleReconnect();
      return;
    }

    // 连接建立成功：重置退避计数，并立即做全量快照对齐
    this.attempt = 0;
    try {
      await this.opts.onSnapshotSync(ac.signal);
    } catch (err) {
      // 快照对齐期间若因 401/403 抛出由上层集中处理；AbortedError 直接退出
      if (ac.signal.aborted || this.stopped) return;
      // 快照未对齐成功时关闭本次流并重连，避免带着不一致状态继续收事件
      try { await response.body.cancel(); } catch { /* 忽略 */ }
      this.scheduleReconnect();
      return;
    }

    const reader = response.body.getReader();
    const decoder = new TextDecoder("utf-8");
    let buffer = "";
    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done || ac.signal.aborted || this.stopped) break;
        buffer += decoder.decode(value, { stream: true });
        // 统一兼容 CRLF 与 LF；按空行（\n\n）切分完整 SSE 帧
        buffer = buffer.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
        let sep;
        while ((sep = buffer.indexOf("\n\n")) !== -1) {
          const rawFrame = buffer.slice(0, sep);
          buffer = buffer.slice(sep + 2);
          this.dispatchFrame(rawFrame);
        }
      }
      // 流结束：冲刷解码器残余字节（通常无完整帧）
      buffer += decoder.decode();
    } catch (err) {
      // AbortError 或网络断开都走下面统一重连判断
    } finally {
      try { reader.releaseLock(); } catch { /* 忽略 */ }
      if (!this.stopped && !ac.signal.aborted && gen === this.generation) {
        this.scheduleReconnect();
      }
    }
  }

  dispatchFrame(rawFrame) {
    const dataLines = [];
    for (const line of rawFrame.split("\n")) {
      if (!line || line.startsWith(":")) continue; // 忽略空行与 `: keepalive` 注释行
      if (line.startsWith("data:")) {
        let v = line.slice(5);
        if (v.startsWith(" ")) v = v.slice(1);
        dataLines.push(v);
      }
      // 忽略 SSE 的 event:/id:/retry: 字段：v1 事件名在 JSON.type 中
    }
    if (dataLines.length === 0) return;
    let msg;
    try {
      msg = JSON.parse(dataLines.join("\n"));
    } catch {
      return; // 非 JSON 帧忽略，不中断流
    }
    if (!msg || typeof msg.type !== "string" || !("payload" in msg)) return;
    this.opts.onEvent(msg.type, msg.payload);
  }
}
```

### 8.4 重连与连接生命周期硬性要求

- 每个浏览器标签页同一时刻**最多一个 SSE 连接**；重复进入页面或重新登录前，先调用旧管理器的 `stop()` 并通过 `AbortController` 真正中止读取。
- 普通断线重连退避序列为 **1、2、4、8、15、30 秒封顶**的指数退避并加入随机抖动（上面的实现使用 ±20% 抖动）。
- 收到 **401**：停止重连循环、清理本地令牌、取消读取并显示登录页。
- 收到 **403 `password_change_required`**：停止普通连接重试，进入改密页（改密成功拿到新 token 后重新启动全新的 SSE 连接管理器）。
- 退出登录必须调用 `stop()`（触发 `abort()`），不能只设置 `stopped = true` 而不中断底层 TCP/HTTP 流。重新登录后必须实例化**新的** `EventStreamManager`（不受旧实例状态影响）。
- 页面隐藏（切到后台标签页）不强制断开连接；页面卸载（`beforeunload`/`pagehide`）必须中止连接。

### 8.5 快照对齐与单调变更序号算法（`sync.js` 契约）

为什么不能“收到事件就直接覆盖快照”或“重连只补拉一次”：拉取 `/config` 的 HTTP 请求在途时，SSE 可能已经推来了更新版本的 `config-changed`，随后到达的 HTTP 响应可能是**拉取开始时刻的旧快照**。必须用本地单调序号防止旧响应覆盖新事件。

对齐流程与规则：

1. **每次建立或重建 SSE 连接成功后，立即执行一次全量快照对齐**，拉取以下端点：
   - `GET /status`
   - `GET /config`
   - `GET /nodes`
   - `GET /speed-urls`
   - `GET /logs?limit=200`
   - `GET /benchmark-runs/latest` —— 若返回 **404 `benchmark_not_found`**，视为 `{ benchmark: null }`（“当前无任务记录”），**绝不能当作连接失败去重试整个同步循环**。
2. 前端为 `status`、`config`、`nodes`、`speed-urls`、`benchmark` 这 5 个可对齐资源各维护一个**本地单调递增的变更序号 `seq`**（初始化为 0，不需要服务端提供序号）。每当收到影响该资源的相关 SSE 事件时，**先递增对应资源的 `seq` 并标记 dirty/失效**，再执行轻量的本地增量更新或仅标记待拉取：
   - `status` 序号：`status-changed` 到达时递增。
   - `config` 序号：`config-changed` 到达时递增；若 `changed_fields` 含 `configured_node`（或字段列表为保守超集）也可同时标记 `nodes`/`status`。
   - `nodes` 序号：`nodes-changed`、`node-updated`、`benchmark-progress`、`config-changed`（涉及节点/自动选优/重置）到达时递增。
   - `speed-urls` 序号：`config-changed` 的 `changed_fields` 含 `speed_url` 或 `speed_urls` 时递增；系统重置/无法精确判断字段的保守 `config-changed` 也应使 `speed-urls` 失效。
   - `benchmark` 序号：`benchmark-started`、`benchmark-progress`、`benchmark-done`、`status-changed`（若 `running` 或活动任务状态可能变化）到达时递增。
3. 每个资源请求记录**开始时刻序号 `startSeq = seq[resource]`**。HTTP 响应返回后，**仅当 `seq[resource] === startSeq` 且当前连接代际未变**时才提交该快照；否则说明请求期间又有新事件到达，**丢弃该响应并重新拉取，循环直到取得稳定快照**（不能只补拉一次）。若期间事件本身携带更高 `revision` 且已直接合并到状态，也不得让较低 `revision` 的迟到快照回退它。

稳定快照拉取参考实现：

```js
export function createSyncState() {
  const seq = { status: 0, config: 0, nodes: 0, "speed-urls": 0, benchmark: 0 };
  const resyncAll = { fn: null };

  return {
    seq,
    // 事件到达时先调用 invalidate(resource)
    invalidate(resource) {
      if (resource in seq) seq[resource] += 1;
    },
    invalidateMany(resources) {
      for (const r of resources) this.invalidate(r);
    },
    // 拉取单个资源直到拿到“请求期间无相关事件干扰”的稳定快照
    async fetchStable(resource, fetcher, commit, isCurrentGen, signal) {
      while (!signal.aborted && isCurrentGen()) {
        const startSeq = seq[resource];
        const data = await fetcher(signal); // 404 benchmark_not_found 在 fetcher 内转为 null
        if (signal.aborted || !isCurrentGen()) return;
        if (seq[resource] === startSeq) {
          commit(data);
          return;
        }
        // seq 变了：丢弃响应并重新拉取
      }
    },
    // 每次建连/resync-required 调用：并发拉取并各自循环至稳定
    async fullSnapshotSync({ apiFetch, commitAll, isCurrentGen, signal }) {
      const run = this;
      const tasks = [
        run.fetchStable("status", (s) => apiFetch("/status", { signal: s }), commitAll.status, isCurrentGen, signal),
        run.fetchStable("config", (s) => apiFetch("/config", { signal: s }), commitAll.config, isCurrentGen, signal),
        run.fetchStable("nodes", (s) => apiFetch("/nodes", { signal: s }), commitAll.nodes, isCurrentGen, signal),
        run.fetchStable("speed-urls", (s) => apiFetch("/speed-urls", { signal: s }), commitAll["speed-urls"], isCurrentGen, signal),
        run.fetchStable("benchmark", async (s) => {
          try {
            return await apiFetch("/benchmark-runs/latest", { signal: s });
          } catch (err) {
            if (err?.status === 404 && err?.code === "benchmark_not_found") return null;
            throw err;
          }
        }, commitAll.benchmark, isCurrentGen, signal)
      ];
      // 日志与统计不进入上述稳定快照循环：日志按快照+去重合并，统计只取最新 SSE 帧
      await Promise.all(tasks);
      const logs = await apiFetch("/logs?limit=200", { signal });
      commitAll.logs(logs);
      void resyncAll;
    }
  };
}
```

4. **各事件的失效映射与合并细节**：
   - `config-changed`：`revision` 推进本地已知全局 `revision`。拉取/合并 `ConfigView` 时只更新表单中**非 dirty** 字段；若远端变更字段与用户 dirty 字段重叠或无法安全合并，标记为“待处理冲突”，展示当前服务端 `revision` 供对比，绝不以旧快照或盲拉新值覆盖用户输入。
   - `changed_fields` 含 `speed_url` 或 `speed_urls`：调用 `invalidate("speed-urls")` 并触发 `speed-urls` 的稳定重拉（因为 `/speed-urls` 返回的 `SpeedUrlList` 才有 `current/items`）。对于重置或字段列表不明确的 `config-changed`（保守超集），同样使 `speed-urls` 失效以覆盖“丢帧/重置后测速链接恢复”的场景。
   - `nodes-changed`：按 `revision` 判断（若事件 `revision` 低于本地节点库已应用的 `revision` 可跳过直接覆盖或触发重拉），替换 `items` 数组；由于该 payload **不含** `configured_node`/`effective_node`，这两个字段保留本地值并依赖后续 `status`/`config`/`nodes` 快照对齐补齐。调用 `invalidate("nodes")` 后再按 `fetchStable` 拉取也可保证严格一致。
   - `node-updated`：按 **`ip + port` 双键**在本地节点数组中定位并替换完整 `node`（不要只按 IP 替换导致不同端口节点串数据，也不要用不含 IP 的旧版 `BenchResult` 逻辑覆盖），并推进本地已知 `revision` 与 `nodes` 序号。
   - `benchmark-progress` / `benchmark-node-started`：更新进度条、当前 `ip:port` 与计数；`benchmark-progress` 中的 `revision` 推进全局已知 `revision`（避免紧接着手动保存配置时用过期 `base_revision` 撞 `config_conflict`）。同时在持久化成功的节点结果上刷新/合并 `/nodes`。
   - `benchmark-done`：检查 `status` 与 `error` 提示用户，并重新拉取 `benchmark-runs/latest`（或对应 `run_id`）和 `/nodes` 快照。
   - `status-changed`：立即更新 `engine` 显示（`effective_node` 为 `null` 或新节点），同时 `invalidate("status")` 并在必要时拉取 `/status`（补全 `active_benchmark_id`、`node_count`、`stats` 等 `EngineStatus` 不含的聚合字段）。自动故障切换只通过此事件及时通知，前端不得只靠定时轮询发现。
   - `resync-required`（`reason: "lagged"`）：立即再次执行完整快照对齐（`fullSnapshotSync`）。
5. **日志与统计的特殊规则**：
   - 日志：先以 `logs?limit=200` 快照填充列表，后续 SSE `log` 帧追加，并统一用 `timestamp + "\u0000" + level + "\u0000" + message` 作为去重键（维护一个定长 Set/环形索引防止内存无限增长，视图缓冲区可限制最近 2000 条）；快照返回的行若已在缓冲中也去重。`LogLine.level` 输出为大写（`TRACE`/`DEBUG`/`INFO`/`WARN`/`ERROR`）。
   - 统计：`stats` 只保留最新一帧更新图表，不参与稳定快照循环，也不推进 `revision`。
6. **全局 `revision` 跟踪**：维护一个由所有配置/节点/测速链接快照及带 `revision` 事件共同推进的 `knownRevision = max(knownRevision, incomingRevision)`。提交 `PUT/PATCH /config` 时使用最新确认同步过的 `base_revision`（避免刚收到节点测速结果已把全局 `revision` 推高，前端还拿旧 `base_revision` 提交导致自身无意义的 `config_conflict`）。
7. **刷新与多标签页恢复**：页面新加载时完全以服务端快照为准，不从旧 `localStorage` 恢复业务状态（`localStorage` 只存令牌和用户主题等纯浏览器偏好）。即使所有 SSE 事件全部丢失，刷新页面后也必须能恢复正确的引擎状态、`effective_node`/`configured_node`、配置、节点、测速链接（`current` 与 `items`）以及正在运行/最近一次的测速任务状态。

---

## 9. CORS（跨源资源共享）规则

- 默认部署为同源（`t5d` 托管静态资源或 nginx 同源反代），**不输出宽松 CORS 头**，也无需配置 `cors_origins`。
- 严格分离跨源部署时，只允许浏览器 `Origin` 请求头与 `web.cors_origins` 中的条目**精确匹配**（scheme、host、port 完全一致，例如配置 `https://console.example.com` 时，`http://console.example.com`、带不同端口的 `https://console.example.com:8443`、任意其他子域都不匹配）。
- **禁止通配符 `*`**（配置值含 `*` 会在启动时校验报错）；**不启用 Cookie 凭据模式**（不返回 `Access-Control-Allow-Credentials: true`，不使用 Cookie 认证）。
- 允许请求头：`Authorization, Content-Type, Accept`；允许方法：`GET, POST, PUT, PATCH, DELETE, OPTIONS`（覆盖本契约全部端点使用的方法）。
- 预检 `OPTIONS` 请求：
  - 不需要 Bearer 令牌，但**同样应用 Origin 白名单与方法/请求头白名单**。
  - 预检被允许时：返回 **`204 No Content`** 空体，带 `Access-Control-Allow-Origin: <请求的精确 Origin>`、`Access-Control-Allow-Methods: GET, POST, PUT, PATCH, DELETE, OPTIONS`、`Access-Control-Allow-Headers: Authorization, Content-Type, Accept`、`Access-Control-Max-Age`（如 `600`）与 `Vary: Origin`。
  - **预检被拒绝时可返回 `403 Forbidden` `application/problem+json`，其中 `code = "forbidden"`**（例如 Origin 在白名单内，但 `Access-Control-Request-Method` 或 `Access-Control-Request-Headers` 含未允许项）；Origin 不在白名单时也可能直接不附带任何 `Access-Control-Allow-*` 头，浏览器同样会因预检不通过而拦截后续实际请求。
  - 客户端与测试不得假定预检一定是 2xx，也不得把“预检 403”误判为“JWT 过期”。
- 对于白名单内的 Origin，**正常响应与错误响应（包括 4xx/5xx 的 Problem Details）都携带一致的 CORS 响应头**与 `Vary: Origin`，确保浏览器端 JS 能读到 401、409、429 等 Problem 的 `code`。
- CORS 只是浏览器的跨源读取限制机制，**不能替代** Bearer 认证、HTTPS/TLS 和防火墙/网络访问控制。

---

## 10. 受信代理、`X-Forwarded-For` 与登录限速来源

### 10.1 `trusted_proxies` 信任边界

- `web.trusted_proxies` 配置项默认值：`["127.0.0.1/32", "::1/128"]`（进程启动时读取生效；非法 IP 或非法 CIDR 前缀如 `/33` 会导致启动配置校验报错）。支持 CIDR（如 `10.0.0.0/8`、`2001:db8::/32`）或单个 IP（自动视为 `/32` 或 `/128`）。
- **只有当 TCP 直连对端 IP（`peer`）落在 `trusted_proxies` 内时**，后端才会读取并采信 `X-Forwarded-For`（下称 XFF）或 `X-Real-IP`。
- **私网 IP 不再被自动信任**：例如直连对端是 `192.168.1.10`，但它不在 `trusted_proxies` 中，那么它发来的 `X-Forwarded-For: 1.2.3.4` 会被直接忽略，来源 IP 仍按 `192.168.1.10` 计算。这防止内网直连客户端伪造来源绕过登录限速。
- `t5d` 后端监听的 `listen` 应保持回环地址（如 `127.0.0.1:10110`），公网只暴露 nginx 443 端口，这样 TCP 直连对端只会是受信的 `127.0.0.1`。

### 10.2 XFF 链解析顺序（从右向左剔除受信代理）

假设直连对端 `peer` 是受信代理，XFF 值为逗号分隔的地址链：

1. 解析链中所有 IP 并去首尾空白；若链为空或存在非法 IP（无法解析的项），本次 XFF 视为无效并回退处理（见 10.3），不会把畸形字符串当来源。
2. 从**最右端**（最接近服务端的代理）开始检查：只要当前位置是对端/上游代理且它在 `trusted_proxies` 中受信，就把它剔除并向左走一格；一旦遇到**第一个不在 `trusted_proxies` 中的地址**，该地址就是最终来源客户端 IP；左侧更前面的值可能是公网客户端伪造注入的，忽略不采信。
3. 若整条链的所有地址都是受信代理，则取链中最左的受信地址作为来源。
4. 例子（与实现单测一致）：
   - 直连对端 `127.0.0.1`（受信），`trusted_proxies = ["127.0.0.1/32", "10.0.0.0/8"]`；
   - 收到 `X-Forwarded-For: 1.1.1.1, 198.51.100.8, 10.0.0.4`；
   - 从右向左：剔除受信的 `10.0.0.4`，下一个 `198.51.100.8` 非受信 -> **来源 IP 确定为 `198.51.100.8`**，最左侧伪造的 `1.1.1.1` 被忽略。

### 10.3 回退与反代头配置原则

- 来源解析优先级（仅在直连对端 `peer` 受信时）：有效的 `X-Forwarded-For` -> 否则有效的 `X-Real-IP` -> 否则回退到 TCP 直连对端 `peer`。
- 直连对端不受信或所有转发头均无效/缺失时：使用 TCP 直连对端 `peer`。**绝不会把空地址或 `0.0.0.0` 当成所有客户端共享的无限重试桶**，从而避免误伤或绕过全局限速语义。
- 反向代理必须正确**覆盖或追加**转发头，不能把不可信客户端自带的 `X-Real-IP` 原样透传。对单层 nginx 终结公网连接的场景，推荐**直接覆盖**（最防伪造）：

```nginx
proxy_set_header X-Real-IP $remote_addr;
proxy_set_header X-Forwarded-For $remote_addr;
# 如果上游链路本身还经过一层可信 CDN/前置代理，才使用追加形式，并把它加入 trusted_proxies：
# proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
```

若使用多层代理且采用 `$proxy_add_x_forwarded_for`（它会在客户端原 XFF 右侧追加 nginx 看到的 `$remote_addr`），由于第 10.2 节是**从右向左剔除受信代理**，只要中间每一跳受信代理都在 `trusted_proxies` 中，左侧伪造的 XFF 前缀依然不会被采信。

---

## 11. 部署模式、HTTPS 反向代理与完整 nginx 示例

### 11.1 三种典型拓扑

| 模式 | 后端配置 | 前端配置 | CORS | 说明 |
|---|---|---|---|---|
| A. 默认同源（单二进制托管） | `web.enabled=true`、`web.serve_static=true`、`web.static_dir=""`（内嵌 `web/` 文件）或填外部目录；`listen="127.0.0.1:10110"` | `api_base_url: "/api/v1"` | 不需要 | 开箱即用；直接访问 `http://127.0.0.1:10110/` |
| B. 同源 nginx HTTPS 反代 | `web.enabled=true`、`web.serve_static=false`（由 nginx 托管静态包）或保持 `true`（由 nginx 把静态请求也反代给 `t5d`） | `api_base_url: "/api/v1"`（默认同源即可） | 不需要 | 生产公网推荐：TLS 在 nginx 终结，`t5d` 只监听 `127.0.0.1:10110` |
| C. 严格分离（API-only + 独立前端） | `web.enabled=true`、`web.serve_static=false`、`listen="127.0.0.1:10110"`、`web.cors_origins=["https://console.example.com"]` | `api_base_url: "https://api.example.com/api/v1"`，nginx 托管独立 `web/` 包 | 精确配置前端 Origin | 前端可由独立 nginx、静态服务器或 CDN 托管；代码和契约零耦合 |

补充要求：

- 非回环监听或跨源生产部署**必须通过 HTTPS 反向代理**（`t5d` 自身不实现 TLS）。若直接把 `listen` 绑到非回环地址而不套 HTTPS，明文 Bearer 令牌会暴露在网络上；如确需绑定非回环地址必须配合防火墙/安全组限制来源。
- `[web]` 段所有字段（含 `cors_origins`、`serve_static`、`static_dir`、`trusted_proxies`、`enabled`、`listen`）都只通过编辑配置文件修改，**进程启动时生效**；修改后需重启 `t5d`。注意 TOML 中 `[web]` 段只出现一次：

```toml
[web]
enabled = true
listen = "127.0.0.1:10110"
username = "admin"
cors_origins = []                       # 严格分离时改为 ["https://console.example.com"]，禁止 ["*"]
serve_static = false                    # 默认单二进制内嵌托管时为 true
static_dir = ""                         # serve_static=true 时生效：空为内嵌 web/，非空为外部静态目录
trusted_proxies = ["127.0.0.1/32", "::1/128"]
# token_ttl_hours = 24
# 其余 password_hash / jwt_secret / must_change_password 由程序自动维护，切勿手工复制到其他环境
```

- 静态目录安全：`static_dir` 非空时服务端必须阻止路径穿越（`../`）、符号链接逃逸与目录列表泄露；`autoindex` 关闭。
- `runtime-config.js` 只配置 `api_base_url`，**绝不把密码、JWT 或任何密钥写进 `runtime-config.js`**。

### 11.2 模式 B：同源 nginx HTTPS（静态前端 + API/SSE 反代）完整示例

假设 `t5d` 配置 `web.serve_static = false`、`listen = "127.0.0.1:10110"`，前端发布包解压到 `/srv/cloudnproxy/web`（该目录为包含 `index.html`、`runtime-config.js` 的目录根）。

```nginx
# /etc/nginx/nginx.conf 的 http { ... } 块内通用设置（若放在 conf.d/*.conf 中，直接放 server 块即可）
# 注意 SSE location 需要长超时和关闭缓冲，普通 location 不需要限制为短超时

server {
    listen 80;
    listen [::]:80;
    server_name console.example.com;

    # 全部跳转 HTTPS（如只需本地回环使用可省略 HTTPS 直接访问，但生产公网强烈建议开启）
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl http2;
    listen [::]:443 ssl http2;
    server_name console.example.com;

    ssl_certificate     /etc/nginx/ssl/console.example.com.crt;
    ssl_certificate_key /etc/nginx/ssl/console.example.com.key;
    ssl_protocols       TLSv1.2 TLSv1.3;
    ssl_session_cache   shared:SSL:10m;
    ssl_session_timeout 10m;

    root /srv/cloudnproxy/web;
    index index.html;
    autoindex off;

    # 与后端 1 MiB 请求体上限对齐；如需确保超限也返回 JSON Problem，可略调高到 2m 由后端判 413
    client_max_body_size 2m;

    # 浏览器安全响应头（与 strict CSP 配套；connect-src 'self' 仅允许同源 API/SSE）
    add_header X-Content-Type-Options "nosniff" always;
    add_header X-Frame-Options "DENY" always;
    add_header Referrer-Policy "no-referrer" always;
    add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self'" always;

    # 探针代理（注意位于源根，不在 /api/v1 下）
    location = /healthz {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
    }

    location = /readyz {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
    }

    # SSE 专用 location：必须放在通用 /api/ 之前或由精确前缀优先匹配
    location /api/v1/events {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;

        # 关闭后端连接池的 Connection: close 头，保证 HTTP/1.1 长连接流式传输
        proxy_set_header Connection "";

        # 透传 Host 与鉴权头（nginx 默认透传 Authorization；显式写出便于审阅）
        proxy_set_header Host $host;
        proxy_set_header Authorization $http_authorization;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;

        # 关键：关闭缓冲与缓存，禁止 gzip 压缩 SSE（如全局开启 gzip 会缓冲流帧）
        proxy_buffering off;
        proxy_cache off;
        gzip off;

        # 读取/发送超时必须大于后端 15 秒 keepalive 间隔，这里设 1 小时
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        chunked_transfer_encoding on;

        # 让后端在出错时直接返回原始响应（含 401/403 Problem JSON 与 CORS 头）
        proxy_intercept_errors off;
    }

    # 所有 /api/ 请求（含 v1）反代到 t5d
    location /api/ {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";

        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;

        # 单节点同步测速 POST /nodes/benchmark 与域名解析可能耗时较长，超时需留足
        proxy_read_timeout 300s;
        proxy_send_timeout 300s;

        proxy_intercept_errors off;

        # 确保后端返回的 CORS 头不被吞掉（同源模式其实不依赖 CORS）
    }

    # index.html 与 runtime-config.js 禁止缓存，保证升级与 API 地址修改立即生效
    location = /index.html {
        add_header Cache-Control "no-store" always;
        add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self'" always;
        add_header X-Content-Type-Options "nosniff" always;
    }

    location = /runtime-config.js {
        # Content-Type 由 nginx mime.types 按 .js 自动输出（勿用 add_header 重复添加同名头）
        add_header Cache-Control "no-store" always;
        add_header X-Content-Type-Options "nosniff" always;
    }

    # 其他无内容哈希的静态模块（js/css/svg 等）每次重新验证
    location / {
        try_files $uri $uri/ /index.html;
        add_header Cache-Control "no-cache" always;
        add_header X-Content-Type-Options "nosniff" always;
        add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self'" always;
    }

    # 禁止访问隐藏文件（如 .git、.env 等）
    location ~ /\. {
        deny all;
    }
}
```

> 如果希望静态文件也由 `t5d` 托管（`web.serve_static = true`），可以只保留 `location / { proxy_pass http://127.0.0.1:10110; ... }` 与上面的 `location /api/v1/events`（把 `location /` 的 `proxy_pass` 写成 `http://127.0.0.1:10110;`，不覆盖响应的 `Cache-Control`），SSE 专用 location 配置保持不变。

### 11.3 模式 C：严格跨源分离部署完整示例

**后端机器**（`api.example.com` 指向的 nginx；`t5d` 配置 `serve_static=false`、`cors_origins=["https://console.example.com"]`）：

```nginx
server {
    listen 80;
    server_name api.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl http2;
    server_name api.example.com;

    ssl_certificate     /etc/nginx/ssl/api.example.com.crt;
    ssl_certificate_key /etc/nginx/ssl/api.example.com.key;
    ssl_protocols       TLSv1.2 TLSv1.3;

    # API 服务不托管页面，CSP 收紧到禁止一切
    add_header Content-Security-Policy "default-src 'none'; frame-ancestors 'none'" always;
    add_header X-Content-Type-Options "nosniff" always;

    client_max_body_size 2m;

    location = /healthz {
        proxy_pass http://127.0.0.1:10110;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
    }

    location = /readyz {
        proxy_pass http://127.0.0.1:10110;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
    }

    location /api/v1/events {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;

        proxy_buffering off;
        proxy_cache off;
        gzip off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_intercept_errors off;
    }

    location /api/ {
        proxy_pass http://127.0.0.1:10110;
        proxy_http_version 1.1;
        proxy_set_header Connection "";
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;

        proxy_read_timeout 300s;
        proxy_send_timeout 300s;
        proxy_intercept_errors off;
    }
}
```

**前端静态服务器**（`console.example.com` 的 nginx，`root` 指向解压后的独立 `web` 静态包）：

```nginx
server {
    listen 443 ssl http2;
    server_name console.example.com;

    ssl_certificate     /etc/nginx/ssl/console.example.com.crt;
    ssl_certificate_key /etc/nginx/ssl/console.example.com.key;
    ssl_protocols       TLSv1.2 TLSv1.3;

    root /srv/cloudnproxy-web;
    index index.html;
    autoindex off;

    # 注意 connect-src 必须显式包含 API Origin：https://api.example.com
    add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self' https://api.example.com" always;
    add_header X-Content-Type-Options "nosniff" always;
    add_header X-Frame-Options "DENY" always;

    location = /index.html {
        add_header Cache-Control "no-store" always;
        add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self' https://api.example.com" always;
    }

    location = /runtime-config.js {
        # Content-Type 由 nginx mime.types 按 .js 自动输出（勿用 add_header 重复添加同名头）
        add_header Cache-Control "no-store" always;
        add_header X-Content-Type-Options "nosniff" always;
    }

    location / {
        try_files $uri $uri/ /index.html;
        add_header Cache-Control "no-cache" always;
        add_header Content-Security-Policy "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; connect-src 'self' https://api.example.com" always;
    }
}
```

同时修改前端包中的 `runtime-config.js`：

```js
window.__CLOUDNPROXY_CONFIG__ = {
  api_base_url: "https://api.example.com/api/v1"
};
```

跨源部署验收要点：

1. `curl -i https://api.example.com/readyz` 返回 200 `{"status":"ready"}`。
2. 从 `https://console.example.com` 打开页面，预检 `OPTIONS https://api.example.com/api/v1/config`（带 `Origin: https://console.example.com` 和 `Access-Control-Request-Headers: authorization,content-type`）返回 204 且 `Access-Control-Allow-Origin: https://console.example.com`。
3. 登录、配置读写、`GET /speed-urls`、批量测速 202 轮询、`/events` 流式接收 `stats` 与 `status-changed` 在同源和跨源两种模式下行为完全一致。
4. HTTPS 页面中没有请求 `http://` 的混合内容报错；响应 401 时前端能正确读取 Problem JSON 并回登录页（若 CORS 头缺失导致读不到 JSON，首先检查 `web.cors_origins` 是否精确匹配且 nginx 没有 `proxy_hide_header` 或错误页替换）。

---

## 12. 登录限速与进程/本地运行限制

### 12.1 登录失败限速（防暴力破解）

- 限速桶按**来源 IP** 维度隔离（来源 IP 按第 10 节受信代理/XFF 规则确定）。
- 连续登录失败达到阈值（当前实现为 **5 次**）后触发指数退避锁定：基础锁定时长 **60 秒**起步，每次再次锁定倍增，上限 **900 秒（15 分钟）**。
- 锁定期间**即使密码输入正确也拒绝登录**，返回 **HTTP 429** 且 `code = "rate_limited"`，并**必须携带 `Retry-After` 响应头**（剩余锁定秒数，整数，`>= 1`）。
  - 客户端收到 429 **不能当作普通 401 密码错误立即重试**，必须按 `Retry-After` 秒数倒计时，至少等待该秒数后再允许重试。
- 成功登录会清除该来源 IP 的失败记录；改密成功会清空认证器的失败计数表。
- 若运维在 nginx 层另外配置 `limit_req` 做外层限流，注意不要让外层共享桶把同一 NAT 出口后的正常请求误伤，也不要对 `/api/v1/events` 使用速率限制导致长连接建立被拒；后端自身的登录锁定始终依赖第 10 节的真实来源 IP。

### 12.2 进程启动、探针与优雅退出

- 以下启动失败会导致 `t5d` **以非零退出码终止进程**，不会留下“代理在跑但管理面悄悄没了”的孤儿状态：
  - 配置文件损坏 TOML、非法监听地址或端口解析失败；
  - 默认配置文件无法写入、迁移写回失败；
  - 认证初始化失败（如 `trusted_proxies` / `cors_origins` 配置非法）；
  - `web.enabled = true` 时 HTTP 端口绑定或 Web 服务启动失败（**不会回退监听 `0.0.0.0`**）。
- `web.enabled = false` 是合法的**显式 headless 模式**：不提供 HTTP/SSE 控制面，代理引擎按 `auto_start` 独立运行。若旧配置缺少 `[web]` 被迁移为 `enabled=false`，启动日志会给出明确的启用方法。
- `GET /healthz` 只表示进程存活；`GET /readyz` 表示配置、Controller 与认证已初始化可接受管理请求。**用户主动调用 `POST /proxy/stop` 停止代理引擎不影响 `/readyz` 的 200 结果**，编排系统不会因正常停代理而误重启进程。

### 12.3 本地退出限制与故障边界（客户端必须了解的硬限制）

- **纯 Web 控制面**：后端进程退出（被 kill、崩溃、系统关机或收到退出信号完成关闭）后，`/api/v1/*`、`/healthz`、`/readyz` 和 SSE **全部不可用**。浏览器端没有 Tauri/本地 IPC 降级通道，也没有离线写操作队列；离线期间的操作按钮应禁用或明确报错，待 SSE 退避重连成功后重新拉取快照恢复。
- **SIGTERM / SIGINT 优雅退出顺序**：停止接收新 HTTP 连接 -> 主动结束所有 SSE 流 -> 停止代理引擎 -> 等待后台任务退出后退出进程。SSE 客户端会读到流 EOF 并按普通断线进入指数退避重连（进程尚未重新起来时连接被拒也继续退避）。
- **release 构建 `panic = "abort"` 限制**：发生不可恢复 panic 时进程直接中止，**不承诺依靠 Rust `Drop` 清理测速互斥或任务状态**。进程重启后，内存中的测速任务记录全部消失（`benchmark-runs/latest` 与 `{run_id}` 返回 404 `benchmark_not_found`），客户端应把它视为“当前无任务记录”并检查 `/nodes` 中已持久化的测速结果。
- **无事件回放与历史任务库**：SSE 不重放历史事件、不支持 `Last-Event-ID` 补帧；测速历史只保留内存中当前/最近一次任务。任何状态恢复最终都以 REST 快照对齐为权威来源。
- **无测速取消接口**：关闭浏览器标签页、刷新页面或调用 `AbortController.abort()` 只会断开当前 HTTP/SSE 请求，**不会取消服务端已经在跑的测速任务**。
- **日志与持久化**：`DELETE /logs` 只清空内存环形日志缓冲区，不删除磁盘日志文件；`log_file` 为空时本就不写日志文件。

---

## 13. 配置与用户迁移

### 13.1 配置文件位置与 `dev.cloudnproxy.app` 目录约定

迁移后配置目录名继续使用 **`dev.cloudnproxy.app`**（与旧 Tauri 桌面版一致，不改变路径）：

- Windows：默认 `%APPDATA%\dev.cloudnproxy.app\config.toml`；
- Linux：优先 `$XDG_CONFIG_HOME/dev.cloudnproxy.app/config.toml`，否则 `$HOME/.config/dev.cloudnproxy.app/config.toml`；
- 也可用 `t5d -f /path/to/config.toml`（`--file`）显式指定配置文件路径。Unix 上配置文件应以仅所有者可读写权限保存（建议 `chmod 600`），因为 `[web]` 内含 `password_hash` 与 `jwt_secret`。

### 13.2 自动配置迁移规则（v0.2.x -> v0.3.0）

迁移器在 `Authenticator::init`、引擎启动/节点持久化以及**任何后台任务**启动**之前**执行，并先读取原始 `toml::Value` 判断键是否原本存在（避免 serde 默认值提前覆盖旧文件语义）：

| 原文件情况 | 迁移后的结果 |
|---|---|
| 配置文件**完全不存在** | 调用新 `Config::default()`：`web.enabled = true`、`web.listen = "127.0.0.1:10110"`、`auto_start = true`，生成全新认证初始化字段 |
| 文件已存在但**完全没有 `[web]` 段** | 按旧版安全默认迁移为 **`web.enabled = false`**、`web.listen = "127.0.0.1:10110"`（回环）和全新认证默认值（**绝不套用新配置的 `enabled = true`，绝不自动对外开启管理面**）。启动日志会给出如何手动启用的说明 |
| 文件已有 `[web]` 段，且**显式写了 `enabled`** | 保留显式 `enabled` 原值（只有**显式 `enabled = true`** 才开启管理面）；`listen` **保留其显式值，未显式写 `listen` 则取回环默认 `127.0.0.1:10110`**；其余已显式配置全部保留，只补齐缺失的认证/默认键。若 `enabled = true` 且 `listen` 为非回环地址（如旧配置遗留 `0.0.0.0:10110`），会保留该显式监听（运维应检查是否需要改回回环并通过 HTTPS 反代暴露） |
| 文件已有 `[web]` 段，但**未显式写 `enabled`** | **安全防意外开放**：即使新配置默认是 `enabled = true`，此处也按旧默认迁移为 **`web.enabled = false`**（不开启管理面）；`listen` **保留其显式值，未显式写则取回环默认 `127.0.0.1:10110`**。若 `enabled = false` 启动日志给出明确启用方法 |
| `auto_start` 与 `autostart_connect` 字段 | 优先级固定：文件已有显式 `auto_start` -> 保留其原值；无 `auto_start` 但有旧 `autostart_connect` -> **取其原值（包括 `false`）** 赋给 `auto_start`；两者都无 -> 默认 `true`。迁移写回后**删除 `autostart_connect`** |
| `config_revision` 字段 | 已存在则保留；缺失时**首次迁移初始化为 `1`**，此后随每次业务写原子递增，重启不复用旧值 |
| 废弃桌面字段 | `autostart`、`start_minimized`、`close_to_tray`、`floating`、`theme`、`autostart_connect` 在迁移写回后不再写入配置文件；`theme` 改由浏览器 `localStorage` 保存。已有业务节点、测速结果、`upstream`/`current_node`、业务监听、`t5_auth` 等全部保留 |

迁移安全保证：

1. **备份**：首次以新格式写回 `config.toml` 之前，先将原配置备份为同目录下的 **`config.toml.v0.2.bak`**；若该备份文件已存在则**绝不覆盖**（保留最原始的 v0.2 备份）。所有写回均使用“同目录临时文件 + 原子替换”。
2. **迁移写失败直接非零退出进程**：不允许带着半迁移配置继续启动认证或引擎。
3. **非法值不静默兜底**：迁移后的非法监听地址、非法端口或损坏 TOML 必须明确报错退出，禁止悄悄恢复为公开默认监听或其他默认值。

### 13.3 桌面版用户升级到 `v0.3.0` 的操作步骤

1. **备份原配置**（复制 `config.toml` 到安全位置；程序迁移时也会自动写一份 `config.toml.v0.2.bak`，但手工再备份一份最稳妥）。如需回滚，也请保留旧版二进制。
2. **安装/下载对应平台的纯后端程序**：
   - Windows：`t5d.exe`（**不再使用/运行 `cloudnproxy.exe` 桌面程序**）；
   - Linux x64：`t5d`（动态链接）或 `t5d-musl`（Alpine/musl 静态链接）。
3. **检查并启用 `[web]`**：
   - 如果原配置缺少 `[web]`（自动迁移后会是 `enabled = false`）、原 `[web]` 未显式写 `enabled`（迁移后同样为 `enabled = false`）或原 `[web] enabled = false`，手工编辑 `config.toml`；
   - 直接修改**已有的** `[web]` 段，设置 `enabled = true` 和 `listen = "127.0.0.1:10110"`，**不要在文件中重复创建第二个 `[web]` 段**（TOML 重复段会解析失败）；
   - **不要只改 `enabled = true` 而留下旧的 `listen = "0.0.0.0:10110"`**——那会把无 TLS 的管理面直接暴露到局域网/公网。
   - 正确示例：
     ```toml
     [web]
     enabled = true
     listen = "127.0.0.1:10110"
     ```
4. **启动 `t5d` 并从控制台启动输出（stderr/stdout 合并的服务日志，如 `journalctl -u cloudnproxy -b`）取得首次生成的随机初始密码**（仅打印一次，不会出现在 Web 日志页），浏览器登录后立即修改密码（改密后旧令牌全部失效，请使用新令牌继续操作）。
5. 浏览器打开 **`http://127.0.0.1:10110/`**（或通过第 11 节配置好的 HTTPS 反代域名访问）。
6. **开机自启改用操作系统服务管理**（systemd / Windows 服务管理器），不再寻找 GUI 的“开机自启”开关（`set_autostart` / `is_autostart_enabled` / `open_config_dir` 命令已删除，无 Web 替代接口；代理引擎是否在进程启动时自动运行由业务字段 `auto_start` 控制）。

Linux `systemd` 单元示例（`/etc/systemd/system/cloudnproxy.service`，显式指定配置文件，避免服务账户 HOME 不确定）：

```ini
[Unit]
Description=CloudNProxy t5d daemon
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=cloudnproxy
Group=cloudnproxy
ExecStart=/usr/local/bin/t5d -f /var/lib/cloudnproxy/config.toml
# 若使用按用户默认目录的配置，也可不写 -f，但要保证该用户的 HOME/XDG_CONFIG_HOME 指向配置所在目录
ExecStop=/bin/kill -TERM $MAINPID
KillSignal=SIGTERM
TimeoutStopSec=30s
Restart=on-failure
RestartSec=3s
# 配置文件含密码散列与 JWT 密钥，建议目录权限 0700、文件权限 0600 且属主为 cloudnproxy

[Install]
WantedBy=multi-user.target
```

网卡绑定权限提示：在 Linux 上绑定特定物理出站网卡（`egress_interface` 指定网卡名）可能需要服务账户具备相应的套接字/网络能力或高权限；若服务以无特权账户运行遇到权限错误，可将 `egress_interface` 改为 **`"system"`**（通过 `PATCH /config` 或配置文件），走系统默认路由（注意此时流量**可能经过本机 TUN/VPN 接口**）。

### 13.4 回滚步骤（v0.3.0 -> v0.2.x）

1. 停止新版 `t5d` 进程（避免运行中继续原子改写 `config.toml` 或递增 `config_revision`）。
2. **同时恢复旧版二进制和配置备份**：把迁移自动生成的 `config.toml.v0.2.bak` 复制回 `config.toml`（或恢复你升级前手工备份的 `config.toml`）。**不能只回滚二进制而保留新版 `config.toml`**：新版配置已删除 `autostart` 等桌面字段、`autostart_connect` 已被移除或重命名，旧版直接读取可能丢失开机自启偏好或字段语义。
3. 新配置中被删除的纯桌面字段只能从上一步恢复的备份中找回。
4. `v1` API 不向旧版前端提供长期兼容承诺，**旧桌面版前端与 `v0.3.0` 后端不要混用**。回滚确认无误后再启动旧版程序。

### 13.5 旧命令与旧接口迁移对照

#### 旧 RPC 命令 -> v1 HTTP 映射表

| 旧命令 | 新接口 |
|---|---|
| `get_status` | `GET /api/v1/status` |
| `get_config`、`apply_config` | `GET` / `PUT` / `PATCH /api/v1/config`（注意脱敏与 `base_revision` 必填，节点与测速链接不再走 config 写） |
| `start_proxy`、`stop_proxy` | `POST /api/v1/proxy/start`、`POST /api/v1/proxy/stop`（无请求体、幂等） |
| `get_logs`、`clear_logs` | `GET` / `DELETE /api/v1/logs`（`level` 参数大小写不敏感；DELETE 返回 204 空体） |
| `resolve_nodes` | `POST /api/v1/nodes/resolve`（`domain` 可省略；区分 0 结果不修改节点库） |
| `benchmark_all` | `POST /api/v1/benchmark-runs`（异步 202，显式传 `only_missing`/`auto_pick` 布尔值） |
| `benchmark_one` | `POST /api/v1/nodes/benchmark`（200 可能是 `BenchResult.status="failed"`） |
| `set_current_node` | `PUT /api/v1/nodes/current` |
| `set_speed_url`、`remove_speed_url` | `PUT /api/v1/speed-urls/current`（body `{url}`）、`DELETE /api/v1/speed-urls?url=...`（百分号编码） |
| `list_interfaces` | `GET /api/v1/interfaces` |
| `set_egress_interface` | `PATCH /api/v1/config`（传 `{"base_revision": ..., "config": {"egress_interface": ...}}`） |
| `reset_data` | `POST /api/v1/system/reset`（body `{"confirmation":"RESET"}`） |
| `check_update` | `GET /api/v1/update` |
| `open_url` | 前端使用普通安全链接 `<a target="_blank" rel="noopener noreferrer">` 或用户手势中的 `window.open`（**不再有后端打开浏览器接口**） |
| `set_autostart`、`is_autostart_enabled`、`open_config_dir` | **已删除，无 Web 替代接口**（开机自启交给 OS 服务管理器，引擎自启由 `auto_start` 配置负责；配置目录路径不在 API 暴露） |

#### 旧 HTTP 通道与旧事件（仅迁移期共存）

- 开发/迁移期（P2–P3 阶段）后端暂存旧 `POST /api/rpc/{cmd}` 与旧 SSE `GET /api/events`，旧 `/api/events` 适配层继续输出**旧事件名、旧字段与旧 payload 形状**，供未改完的旧 UI 使用。
- 前端切换到 v1 后，所有请求只走 `/api/v1`，SSE 只走 `/api/v1/events`。**P4 阶段会彻底删除 `/api/rpc/*`、旧 `/api/events`、`src-tauri/`、`__TAURI__` 调用、mock 演示数据与 `tray-*` 事件**；最终发布版 `v0.3.0` 只提供 v1 契约。

新旧 SSE 事件差异速查（帮助旧代码迁移，避免误订阅旧名）：

| 旧 SSE `type` / 形状 | v1 SSE `type` / `payload` | 主要变化 |
|---|---|---|
| `stats`（旧字段可能含 `up_rate`/`down_rate` 等内部名） | `stats` -> `StatsTick` | 速率字段固定为 `up_bytes_per_second` / `down_bytes_per_second` |
| `log` | `log` -> `LogLine` | 统一 `timestamp`（RFC 3339 UTC 字符串）/ `level`（大写）/ `message` |
| `bench-started`（单节点开始） | `benchmark-started` -> `BenchmarkRun` **和** `benchmark-node-started` -> `{run_id,index,total,ip,port}` | 新增任务级 `benchmark-started` 携带 `run_id`，节点开始事件带 `run_id` 与 `port` |
| `bench-progress`（`index,total,ip,result`） | `benchmark-progress` -> `{run_id,index,total,ip,port,result,revision}` | 带 `run_id`、`port` 与持久化后的 `revision` |
| `bench-done`（`total`） | `benchmark-done` -> `BenchmarkRun` | 携带完整任务终态（`status`、`error`、计数、`finished_at`） |
| `nodes-changed`（裸 `Node[]` 数组） | `nodes-changed` -> `{items: Node[], revision}` | 由裸数组改为包装对象并带 `revision` |
| `node-updated`（不含 IP 的 `BenchResult`） | `node-updated` -> `{node: Node, revision}` | 必须带 `node.ip`/`node.port` 以便按 `ip+port` 精确更新 |
| `status-changed` | `status-changed` -> `EngineStatus` | 字段对齐 `EngineStatus`（`effective_node` 停止时为 `null`） |
| `config-changed`（无字段或空对象） | `config-changed` -> `{revision, changed_fields}` | 必带 `revision` 与 `changed_fields` |
| `tray-*`（托盘相关事件） | **已删除** | 最终纯 Web 产品无托盘 |

---

## 14. 文档维护与版本规则

1. 任何 API 路由、请求/响应字段、状态码、错误码或 SSE 事件变更，必须在**同一个 PR** 中同步更新：
   - `docs/openapi.yaml`（唯一机器可读 Schema）；
   - `docs/API.md`（本文说明、示例与部署/迁移指南）；
   - 契约测试与路由测试（路由方法/路径/状态码/字段与 OpenAPI 对照）。
2. 兼容性边界：
   - v1 内**只允许兼容新增响应字段**（客户端必须忽略未知响应字段）；请求 DTO 仍然拒绝未知字段。
   - 删除响应字段、改变字段类型或含义、收紧 `nullable`、新增必填请求字段或改变路由语义都属于破坏性变更，**必须升级主 API 版本**（例如未来 `/api/v2`）。
3. 实现与文档冲突时不得自行选择其中一方，必须先在 PR 中明确修正契约或实现并过评审。
4. 发布说明（Release Notes）必须引用第 13 节迁移与回滚说明，并明确标注 `v0.3.0` 相对桌面版的**破坏性变更**（删除 GUI/Tauri、删除旧 RPC 与旧 SSE、变更配置和认证契约，同时保留 Windows `t5d.exe` 与 Linux `t5d`/`t5d-musl` 后端）。

| 文档版本 | 日期 | 变更 |
|---|---|---|
| v1.0 | 2026-12-25 | 对应主文档 v1.0 实施基线：建立完整 `/api/v1`（27 个操作）与 `/healthz`、`/readyz` 的 OpenAPI 3.0.3 与 API 指南；补充 `forbidden` 错误码（CORS 预检拒绝可返回 403）、`PUT /speed-urls/current` `{url}`、ConfigView 不含 `speed_url(s)`/`nodes` 与 `changed_fields` 刷新规则、`configured_node` 的 `ip:port`（IPv6 `[ip]:port`）格式、`LogLine.level` 大写与 `level` 参数大小写不敏感规则、`NodeSelection.effective_node` 为 `string\|null`；给出完整 SSE 解析、快照序号对齐、认证改密轮换、CORS、受信代理 XFF、nginx HTTPS/SSE 双模式示例、限流与退出限制和迁移回滚指南 |
| v1.0-r2 | 2026-12-25 | 与主文档同步小修：Problem.code 与全端点增加 405 `method_not_allowed`（公共响应 `MethodNotAllowed`）；成功 JSON `Content-Type` 统一表述为 `application/json`（UTF-8）；改密按原字符串校验（不 trim 首尾空白，长度与纯数字均基于原串）；迁移规则明确已有 `[web]` 但未显式写 `enabled` 时按 `enabled=false` 安全默认（`listen` 保留显式值或回环默认），仅显式 `enabled=true` 开启 |
