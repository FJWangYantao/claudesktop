# 本地控制接口（HTTP+JSON）

默认关闭。开启后 `claudesktop` 在 `127.0.0.1` 上监听一个受控接口，外部桌面 agent 可以
列会话 / 新建会话 / 发消息 / 查询状态与最新回复 / 代答审批与 `ask_user` 提问 / 停止回合；
所有动作都走现有的内核与历史持久化，界面同步更新。

## 开启与发现

- 设置页「通用 · 数据 · 本地控制接口」开关，或环境变量 `CLAUDESKTOP_CONTROL=1`
  （`1` / `true` / `yes` / `on` 开启，其余显式值关闭）。
- 端口：默认 `0`（系统分配），可用 `CLAUDESKTOP_CONTROL_PORT` 固定。
- Token：随机 32 字节（64 位十六进制），可用 `CLAUDESKTOP_CONTROL_TOKEN` 覆盖。
- 启动后写 `<数据目录>/control.json`（临时文件写完原子改名；Unix `0600`）。
  关闭开关或进程退出时删除，且只删 `pid` + `token` 都是本实例的那份。

```json
{
  "version": 1,
  "pid": 12345,
  "url": "http://127.0.0.1:54321",
  "token": "<64-hex-token>",
  "started_at_ms": 1700000000000
}
```

数据目录默认 `%APPDATA%\claudesktop`，可用 `CLAUDESKTOP_DATA_DIR` 隔离。

## 安全边界

1. 只绑 `127.0.0.1`，不做 `0.0.0.0`。
2. 只放行回环 `Host`（`127.0.0.1` / `localhost` / `[::1]`，可带端口），其余 `403`（挡 DNS rebinding）。
3. 所有 `/v1/*` 都要 `Authorization: Bearer <token>`（常量时间比较），否则 `401`。
4. 不回 `Access-Control-Allow-Origin`；响应统一 `Cache-Control: no-store`、
   `X-Content-Type-Options: nosniff`、`Connection: close`。
5. 请求头 ≤ 64 KiB、请求体 ≤ 16 MiB（超限 `413`），读写超时 10 秒。

## 约定

- 成功：`{"ok": true, ...}`；失败：`{"ok": false, "error": "<原因>"}`。
- 会话路径参数 `{id}` 依次尝试：`active`（当前激活）、进程内数字令牌（`token`，
  新建未落盘也可用）、持久化 ID（`meta.id`）、内核会话 ID（`acp_id`）。临时侧问会话不暴露。
- `session.status`：`waiting_permission` / `waiting_question`（优先于 `running`）、
  `stopping` / `loading` / `resuming` / `running`、`failed`、`idle`；
  等待期间会话被删时，等待者拿到 `status: "closed"`。

## 路由

| 方法与路径 | 说明 |
|---|---|
| `GET /v1/health` | `version` / `app_version` / `pid` / `active_token` / `session_count` |
| `GET /v1/sessions` | `active_token` + `sessions: [SessionDetail]` |
| `POST /v1/sessions` | 新建：`{ cwd?, kind?: "code"\|"chat", kernel?: "builtin"\|"acp:<id>"\|"demo", mode?, activate? }`，回 `201`。`demo` 是内置演示回放，只给验收 / 联调用；`cwd` 必须是已存在的绝对路径 |
| `GET /v1/sessions/{id}` | 状态 + 最新回复；`?messages=N` 带最近 N 条，`?load=1` 触发按需读历史 |
| `POST /v1/sessions/{id}/messages` | `{ text, images?, wait?, timeout_ms?, queue?, activate? }` |
| `POST /v1/sessions/{id}/stop` | 停止当前轮并清掉待发的用户消息 |
| `POST /v1/sessions/{id}/permission` | `{ request_id?, option_id?, kind?, cancel?, wait?, timeout_ms? }` |
| `POST /v1/sessions/{id}/question` | `{ request_id?, choices?, form?, action?, wait?, timeout_ms? }` |

`SessionDetail` 关键字段：`token`、`id`、`acp_id`、`title`、`kind`、`kernel`、`cwd`、`model`、
`busy`、`status`、队列条数 `queued`、`last_reply`、`last_error`、`pending_permission`、
`pending_question`、可选 `recent_messages`。

`images` 是 `[{ "media_type": "image/png", "data": "<base64>" }]`。

### 发送与等待

- `wait: false`（默认）立即回 `{ "accepted": true, "session": ... }`。
- `wait: true` 挂起 HTTP 请求，直到这一轮结束、出错、停止，或停在待审批 / 待提问：
  回 `{ "ok": true, "timed_out": false, "session": ... }`。到 `timeout_ms`（默认 120 秒，
  夹在 `1000..=3600000` 毫秒）仍未结束则回 `{ "timed_out": true, "session": ... }`，
  会话照常继续跑。自研内核让出主轮去后台等子任务时，HTTP 等待跟随主轮结束，后续报告会再唤醒会话。
- 会话正在跑且 `queue: false` 回 `409`；`queue: true` 进排队（和输入框里忙时发的消息一样）。
- 只要 `wait=true` 返回了 `waiting_permission` / `waiting_question`，就可以分别调
  `/permission`、`/question` 代答。审批选项按 `option_id`（`pending_permission.options[].option_id`）
  或 `kind`（`allow_once` / `allow_always` / `reject_once` / `reject_always`）挑；
  `cancel: true` 表示取消。提问的 `action` 取 `self_answer` / `model_decides` / `cancel`，
  或给 `answers`（每题一个 `{ selected: [下标…], custom: "自己说的文本" }`，长度必须等于题数、
  下标不能越界、每题至少要有选项或一句自定义文本；多选题就靠 `selected` 给多个下标）、
  `choices`（旧写法，每题一个选项下标）/ `form`（ACP 表单字段）。
- 自研内核运行中收到 `/stop` 时，停止当前轮及它发起的子任务和等待，先前轮次的后台任务可以继续送回结果。主会话空闲时收到 `/stop`，会停止仍在运行的子任务并清除尚未领取的子任务续办。
- 应用退出时挂着的 `wait=true` 回 `503`（不是超时）；同时在处理的连接上限 64，超出直接 `503`。

## PowerShell 闭环示例

```powershell
$d = Get-Content "$env:APPDATA\claudesktop\control.json" -Raw | ConvertFrom-Json
$h = @{ Authorization = "Bearer $($d.token)" }

# 新建会话（不抢当前标签）
$s = Invoke-RestMethod -Method Post "$($d.url)/v1/sessions" -Headers $h `
    -ContentType application/json -Body '{"kind":"code","cwd":"D:\\work\\demo"}'
$id = $s.session.token

# 发一条并等这一轮结束
$r = Invoke-RestMethod -Method Post "$($d.url)/v1/sessions/$id/messages" -Headers $h `
    -ContentType application/json -Body '{"text":"看一下 README","wait":true,"timeout_ms":180000}'

while ($r.session.status -eq 'waiting_permission') {
    $p = $r.session.pending_permission
    $body = @{ request_id = $p.request_id; kind = 'allow_once'; wait = $true } | ConvertTo-Json
    $r = Invoke-RestMethod -Method Post "$($d.url)/v1/sessions/$id/permission" -Headers $h `
        -ContentType application/json -Body $body
}

$r.session.last_reply
```

停止：`Invoke-RestMethod -Method Post "$($d.url)/v1/sessions/$id/stop" -Headers $h`。

curl 同理，带上 `-H "Authorization: Bearer <token>"` 即可；`Host` 会由客户端自动写成回环地址。

## 实现位置

- `apps/desktop/src/control.rs`：纯 `std` TCP + HTTP 解析、鉴权、发现文件、Server 句柄。
- `apps/desktop/src/app/control.rs`：动作落到会话、`wait=true` 等待者与超时。
- 默认关闭时：不监听端口、不起线程、不写发现文件（零常态开销）。
