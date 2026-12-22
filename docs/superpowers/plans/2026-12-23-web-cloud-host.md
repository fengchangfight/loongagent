# Web surface：云主机改造（不自动开浏览器 / Basic Auth 参数 / SSE 替换 WebSocket）

**Goal:** 让 `loongagent web` 能放到云主机上 serve：不再 `open::that` 拉起本地浏览器；像 `kb` 一样通过 `--bind/--port/--user/--password` 参数化；浏览器与内核之间用 SSE（服务器→浏览器）+ HTTP POST（浏览器→服务器）替换 WebSocket。

**Architecture:** `crates/web` 的传输层从单条 WebSocket 长连接改为两个 HTTP 端点：`POST /rpc`（浏览器发 JSON-RPC request，服务器立即返回受理回执）+ `GET /events`（SSE 长连接，推送 RPC 响应与内核事件）。`app.rs` 的 `Outbox` 队列、`dispatch_surface` 派发逻辑、`forward`/`exchange_turn` 桥接全部保留，只换传输层。认证照搬 `kb` 的 HTTP Basic Auth，删掉一次性 token。

**Tech Stack:** Rust std `TcpListener`（无框架）、Server-Sent Events（`text/event-stream`）、`base64`（Basic Auth）、浏览器 `EventSource` + `fetch`。

**Decisions（全 A，已与用户确认）:**
- D1 浏览器行为：完全删掉 `open::that`，只 `println!` URL。
- D2 传输：SSE + POST 替换 WebSocket，删 `tungstenite` 依赖，不留备选。
- D3 认证：照搬 `kb` 的 Basic Auth（`--user/--password`，密码可读 `LOONG_WEB_PASSWORD`），删掉一次性 token 机制。
- D4 绑定：默认仍 `127.0.0.1`，云主机显式 `--bind 0.0.0.0`。
- D5 HTTPS：不在进程内做 TLS，交给反代（nginx/caddy）。
- D6 多 tab：事件 broadcast 给所有 SSE 客户端；`session.list/new/resume` 等会话状态由内核单 session 模型保证一致性。这是"单 surface 单 user"假设的延伸。
- D7 `Outbox` 队列与 `outbox_was_drained` 竞态规避逻辑原封不动。

---

## 文件影响面

**Rust 后端：**
- `crates/web/src/lib.rs`：`WebConfig` 加 `user/password` 字段；`handle` 里加 `basic_auth` 检查（照搬 `kb.rs:145-162`）；删 `/ws` 路由与 `websocket_web`；新增 `POST /rpc`、`GET /events`（SSE）；`POST /api/interrupt` 保留。
- `crates/web/src/app.rs`：删 `ws_read` 线程与 `read`/writer 分离；`run` 接收一个 `inbound: Receiver<String>`（来自 `/rpc` POST）+ 一个 `outbound` 发送端（往 SSE 流写）；`forward`/`exchange_turn` 的签名从 `writer: &mut TcpStream` 改为 `out: &dyn Fn(String)` 或 channel；`read_inbound` 从 channel 收。模块内 ws 集成测试（`run_forwards_…` 等 ~800 行）改为用 channel 驱动。
- `crates/web/Cargo.toml`：删 `tungstenite`。
- `crates/cli/Cargo.toml`：删 `tungstenite`（确认未被其他 target 用）。
- `crates/cli/src/web.rs`：删 `open::that`；加 `--user/--password` 参数（照搬 `kb.rs:35-59` 的解析与校验）；删 token 生成与 `#token=` URL 拼接；`println!` 完整 URL。
- `crates/cli/src/kb.rs`：把 `basic_auth` 函数提取到 `crates/web/src/lib.rs` 或一个共享位置，让 `kb` 和 `web` 复用。

**前端：**
- `crates/web/src/app.js`：
  - `new WebSocket(wsUrl)` → `new EventSource('/events')`；`es.onmessage = ev => handleMessage(JSON.parse(ev.data))`。
  - `call(method, params)`：`pending.set(id, …)` → `fetch('/rpc', {method:'POST', headers:{'Content-Type':'application/json'}, body: JSON.stringify(req)})`；响应从 `handleMessage` 里的 `id` 匹配 resolve。
  - 删 `location.hash`/`#token=`/`localStorage` token 逻辑；删 `wsUrl`、`wsProto`。
  - 重连：EventSource 自带自动重连（浏览器默认 ~3s），删自己 `setTimeout` 重连逻辑；`es.onerror` 里更新连接状态 UI。
  - `interrupt`/`browse` 仍是 `fetch` POST，不变。

**测试：**
- `crates/cli/tests/web_surface.rs`：WebSocket 客户端换成「一个线程读 SSE（`TcpStream` + 逐行解析 `data: `）+ 主线程发 HTTP POST `/rpc`」。握手从 `Sec-WebSocket-Key` 改为 `GET /events HTTP/1.1` + 读流。每条测试的 `session.list` 请求改走 POST `/rpc` + 从 SSE 读响应。
- `crates/web/src/app.rs` 内 `#[cfg(test)]`：把 `ws_pair`/`ws_send`/`ws_recv_json` 换成 channel pair；`read_http_request` 不再需要，直接用 channel 注入 inbound。

**文档：**
- `docs/design/web-surface.md`：重写 §1（打开方式、认证）、§2（HTTP surface：`/events`、`/rpc`、`/api/interrupt`）；同步 token 相关段落。
- `docs/design/surfaces.md` §4/§7：同步「WebSocket」→「SSE + POST」。
- `README.md` quickstart 若提到 web，同步。
- `crates/web/src/lib.rs`、`app.rs` 的模块契约头（`//!`）同步。

**Gates:**
- `scripts/check.sh` 全绿（含 `check-modules.py` 契约、`check-docs.py` 链接与预算）。

---

## 实施顺序（每步可独立验证）

1. **提取共享 Basic Auth**：把 `kb.rs` 的 `basic_auth` 移到 `crates/web/src/lib.rs`（或新建 `crates/web/src/auth.rs`），`kb.rs` 改为调用。跑 `cargo test -p loong-web` 与 kb 相关测试确认无回归。
2. **`WebConfig` 加认证字段**：`user: Option<String>`、`password: Option<String>`；`handle` 在所有路由前做 `basic_auth` 检查。`kb.rs` 切到共享实现。
3. **`POST /rpc` + `GET /events` SSE**：在 `lib.rs` 加两个路由；`app.rs` 的 `run` 改为吃 `Receiver<String>`（inbound）+ `Sender<String>`（outbound→SSE）。单测驱动 `app.rs` 内部测试改 channel。
4. **删 WebSocket**：`/ws` 路由、`websocket_web`、`tungstenite` 依赖全删。`lib.rs` 内 ws 测试删/改。
5. **CLI 参数**：`web.rs` 加 `--user/--password`，删 `open::that` 与 token。`println!` URL。
6. **前端 `app.js`**：EventSource + fetch('/rpc')。手工 `cargo run -- web` 打开浏览器验证一轮 prompt → delta → done。
7. **集成测试 `web_surface.rs`**：改 SSE + POST。跑绿。
8. **文档同步**：web-surface.md、surfaces.md、README、模块契约头。
9. **全量 `scripts/check.sh`**。

每步跑 `cargo test -p loong-web -p loongagent` 保绿。

## 验证

- `cargo test -p loong-web` 单测绿（含 Basic Auth 单测、SSE 流单测）。
- `cargo test -p loongagent --test web_surface` 集成测试绿（SSE + POST 全套）。
- 手工：`cargo run -- web --bind 127.0.0.1 --port 8080` 不拉起浏览器，打印 URL；浏览器打开能跑一轮对话。
- 手工：`--user alice --password secret` 起服务，`curl` 无 Auth 头得 401，带 Auth 头得 200；浏览器开页面弹 Basic Auth 框。
- `scripts/check.sh` 全绿。
