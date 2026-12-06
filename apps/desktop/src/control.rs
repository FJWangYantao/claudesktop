//! 本地受控 HTTP+JSON 控制接口（默认关闭）。
//!
//! 外部桌面 agent 读 `<数据目录>/control.json` 拿到地址和 Bearer Token，再走 `/v1` 路由
//! 列会话 / 新建 / 发消息 / 应答审批与提问 / 停止。所有动作都转成 [`ControlEnvelope`]
//! 交给 GPUI 主线程执行（见 `app/control.rs`），本模块只用 `std` 的 TCP 和线程，
//! 不依赖 gpui，也不在空闲时轮询（只有一个阻塞的 `accept`）。

use crate::parallel_trace::{ControlProbe, Stamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;

/// 请求头上限：超过直接回 413。
const HEADER_LIMIT: usize = 64 * 1024;
/// 请求体上限：16 MiB（图片直接内联 base64，够用）。
pub(crate) const BODY_LIMIT: usize = 16 * 1024 * 1024;
/// 读写超时：慢客户端不能一直占着 worker 线程。
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// 等主线程回话的上限（请求自己可以带更长的 `timeout_ms`）。
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// 同时在处理的连接上限：超出的直接回 503，不无限起线程。
const MAX_CONNECTIONS: usize = 64;
/// 发现文件的格式版本。
const DISCOVERY_VERSION: u32 = 1;

/// 一个动作：由 HTTP 层解析好，主线程负责执行。
pub(crate) enum ControlAction {
    Health,
    Models,
    GetSettings,
    PatchSettings(Box<PatchSettingsRequest>),
    ListSessions,
    CreateSession(CreateSessionRequest),
    GetSession { id: String, messages: usize, load: bool },
    ConfigureSession { id: String, req: SessionConfigRequest },
    SendMessage { id: String, req: SendMessageRequest },
    StopSession { id: String },
    Permission { id: String, req: PermissionRequest },
    Question { id: String, req: QuestionRequest },
    GetGoal { id: String },
    StartGoal { id: String, req: StartGoalRequest },
    ResumeGoal { id: String, req: ResumeGoalRequest },
    StopGoal { id: String },
}

/// 交给主线程的一件活：执行完通过 `reply` 回一个响应。
pub(crate) struct ControlEnvelope {
    pub(crate) action: ControlAction,
    pub(crate) reply: SyncSender<HttpResponse>,
    pub(crate) probe: ControlProbe,
}

impl ControlEnvelope {
    /// 主线程回话（对端可能已经超时走了，发不出去就丢掉）。
    pub(crate) fn respond(self, response: HttpResponse) {
        let _ = self.reply.send(response);
    }
}

/// 一个 JSON 响应。
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) body: Value,
}

impl HttpResponse {
    pub(crate) fn ok(body: Value) -> Self {
        Self { status: 200, body }
    }

    pub(crate) fn created(body: Value) -> Self {
        Self { status: 201, body }
    }

    pub(crate) fn error(status: u16, message: impl Into<String>) -> Self {
        Self { status, body: json!({ "ok": false, "error": message.into() }) }
    }
}

// ---------- 请求 DTO（serde 直接解析请求体） ----------

/// 区分「JSON 里没传这个字段」（`None`）和「显式传了 `null`」（`Some(None)`）。
fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// 服务商档案选择器：接受下标（`0` / `1`）或档案名（如 `"magpie"` / `"DeepSeek"`）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub(crate) enum ProfileSelector {
    Index(usize),
    Name(String),
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct CreateSessionRequest {
    pub(crate) cwd: Option<String>,
    /// `code` / `chat`
    pub(crate) kind: Option<String>,
    /// `builtin` / `acp:<档案 ID>`
    pub(crate) kernel: Option<String>,
    pub(crate) mode: Option<String>,
    /// 可选：自研内核建完后立即选定的服务商来源与模型
    pub(crate) profile: Option<ProfileSelector>,
    pub(crate) model: Option<String>,
    /// 可选：建完后立即设定的思考档位（`null` / `""` 表示跟随默认）
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(crate) thinking: Option<Option<String>>,
    /// 可选：聊天会话是否联网
    pub(crate) web: Option<bool>,
    /// 建完是否切到这块标签（默认 false，不抢用户当前会话）
    pub(crate) activate: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SessionConfigRequest {
    /// 自研内核的服务商来源（下标或名称）
    pub(crate) profile: Option<ProfileSelector>,
    /// 切换本会话的模型
    pub(crate) model: Option<String>,
    /// 切换本会话的思考档位；`null` / `""` 表示回到默认
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(crate) thinking: Option<Option<String>>,
    /// 切换权限模式 ID
    pub(crate) mode: Option<String>,
    /// 聊天会话的联网开关
    pub(crate) web: Option<bool>,
    /// 是否顺便切到这块标签
    pub(crate) activate: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PatchAutoModeRequest {
    pub(crate) enabled: Option<bool>,
    pub(crate) use_session_model: Option<bool>,
    pub(crate) model: Option<String>,
    pub(crate) environment: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PatchOrchestratorModel {
    pub(crate) profile: ProfileSelector,
    pub(crate) model: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PatchOrchestratorRequest {
    pub(crate) enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(crate) planner: Option<Option<PatchOrchestratorModel>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(crate) executor: Option<Option<PatchOrchestratorModel>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PatchChatSettingsRequest {
    pub(crate) model: Option<String>,
    pub(crate) web: Option<bool>,
    pub(crate) instructions: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct PatchSettingsRequest {
    pub(crate) kernel: Option<String>,
    pub(crate) default_profile: Option<ProfileSelector>,
    pub(crate) default_model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(crate) default_thinking: Option<Option<String>>,
    pub(crate) max_steps: Option<usize>,
    pub(crate) subagent_model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub(crate) subagent_thinking: Option<Option<String>>,
    pub(crate) subagent_concurrency: Option<usize>,
    pub(crate) auto_mode: Option<PatchAutoModeRequest>,
    pub(crate) orchestrator: Option<PatchOrchestratorRequest>,
    pub(crate) chat: Option<PatchChatSettingsRequest>,
    pub(crate) usage_gateway: Option<bool>,
    pub(crate) gateway_bodies: Option<bool>,
    pub(crate) suggestions: Option<bool>,
    pub(crate) next_suggestion: Option<bool>,
    pub(crate) suggest_model: Option<String>,
    pub(crate) memory_suggest: Option<bool>,
    pub(crate) view_mode: Option<String>,
    pub(crate) appearance: Option<String>,
    pub(crate) theme: Option<String>,
    pub(crate) code_theme: Option<String>,
    pub(crate) font_scale: Option<f32>,
    pub(crate) font_family: Option<String>,
    pub(crate) content_align: Option<String>,
    pub(crate) wide_reading: Option<bool>,
    pub(crate) sidebar_grouping: Option<String>,
    pub(crate) sidebar_kernel_status: Option<bool>,
    pub(crate) motion: Option<String>,
    pub(crate) wheel_motion: Option<String>,
    pub(crate) ambient_prism: Option<String>,
    pub(crate) show_companion: Option<bool>,
    pub(crate) companion: Option<String>,
    pub(crate) notifications: Option<bool>,
    pub(crate) permission_sound: Option<bool>,
    pub(crate) auto_load_images: Option<bool>,
    pub(crate) close_action: Option<String>,
    pub(crate) space: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct StartGoalRequest {
    pub(crate) objective: String,
    pub(crate) images: Vec<ImageInput>,
    pub(crate) wait: bool,
    /// `"goal"`（默认，等到目标完成或停在待交互）/ `"turn"`（只等当前主轮）
    pub(crate) wait_mode: Option<String>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) queue: bool,
    pub(crate) activate: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ResumeGoalRequest {
    pub(crate) wait: bool,
    /// `"goal"`（默认）/ `"turn"`
    pub(crate) wait_mode: Option<String>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) activate: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct SendMessageRequest {
    pub(crate) text: String,
    /// `[{ "media_type": "image/png", "data": "<base64>" }]`
    pub(crate) images: Vec<ImageInput>,
    /// true = 等这一轮结束再回（按 `session` 的状态判断）
    pub(crate) wait: bool,
    pub(crate) timeout_ms: Option<u64>,
    /// 忙的时候排队（false = 回 409）
    pub(crate) queue: bool,
    /// 发之前切到这块标签
    pub(crate) activate: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ImageInput {
    #[serde(default)]
    pub(crate) media_type: String,
    #[serde(default)]
    pub(crate) data: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct PermissionRequest {
    /// 不填 = 最早那条待审批
    pub(crate) request_id: Option<u64>,
    pub(crate) option_id: Option<String>,
    /// 按种类选（allow_once / allow_always / reject_once / reject_always）
    pub(crate) kind: Option<String>,
    pub(crate) cancel: bool,
    pub(crate) wait: bool,
    pub(crate) timeout_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct QuestionRequest {
    /// 不填 = 最早那条待回答
    pub(crate) request_id: Option<u64>,
    /// 每题选中的选项下标（旧的单选写法，仍兼容）
    pub(crate) choices: Option<Vec<usize>>,
    /// 每题的完整回答：`[{ "selected": [0, 2], "custom": "自己说" }]`
    pub(crate) answers: Option<Value>,
    /// ACP 表单：`[{ "id": "field", "value": { "kind": "text", "value": "..." } }]`
    pub(crate) form: Option<Value>,
    /// `self_answer` / `model_decides` / `cancel` / `choices` / `answers`
    pub(crate) action: Option<String>,
    pub(crate) wait: bool,
    pub(crate) timeout_ms: Option<u64>,
}

impl SendMessageRequest {
    pub(crate) fn wait_timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(120_000).clamp(1_000, 3_600_000))
    }
}

impl PermissionRequest {
    pub(crate) fn wait_timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(120_000).clamp(1_000, 3_600_000))
    }
}

impl QuestionRequest {
    pub(crate) fn wait_timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(120_000).clamp(1_000, 3_600_000))
    }
}

impl StartGoalRequest {
    pub(crate) fn wait_timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(120_000).clamp(1_000, 3_600_000))
    }
}

impl ResumeGoalRequest {
    pub(crate) fn wait_timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.unwrap_or(120_000).clamp(1_000, 3_600_000))
    }
}

// ---------- 发现文件 ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ControlDiscovery {
    pub(crate) version: u32,
    pub(crate) pid: u32,
    pub(crate) url: String,
    pub(crate) token: String,
    pub(crate) started_at_ms: u64,
}

/// 发现文件路径：`<数据目录>/control.json`。
pub(crate) fn discovery_path() -> Option<PathBuf> {
    claudesktop_core::default_data_dir().ok().map(|dir| dir.join("control.json"))
}

/// 读取发现文件（找不到 / 坏掉都回 None）。
pub(crate) fn read_discovery(path: &Path) -> Option<ControlDiscovery> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

// ---------- 服务句柄 ----------

/// 本地控制服务；`Drop` 时停线程、清理发现文件（只删本实例写的那个）。
pub(crate) struct ControlServerHandle {
    addr: SocketAddr,
    token: String,
    discovery: Option<PathBuf>,
    pid: u32,
    shutdown: Arc<AtomicBool>,
    accept: Option<std::thread::JoinHandle<()>>,
}

impl ControlServerHandle {
    /// 按设置和环境变量启动：端口 `CLAUDESKTOP_CONTROL_PORT`（默认 0 由系统分配），
    /// Token `CLAUDESKTOP_CONTROL_TOKEN`（默认随机 64 位十六进制）。
    pub(crate) fn start(
        tx: futures::channel::mpsc::UnboundedSender<ControlEnvelope>,
    ) -> std::io::Result<Self> {
        let port = std::env::var("CLAUDESKTOP_CONTROL_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .unwrap_or(0);
        let token = std::env::var("CLAUDESKTOP_CONTROL_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(generate_token);
        let discovery = discovery_path();
        Self::start_on(SocketAddr::from(([127, 0, 0, 1], port)), token, discovery, tx)
    }

    /// 指定地址 / Token / 发现文件（单测也走这里）。
    fn start_on(
        addr: SocketAddr,
        token: String,
        discovery: Option<PathBuf>,
        tx: futures::channel::mpsc::UnboundedSender<ControlEnvelope>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let pid = std::process::id();
        let url = format!("http://127.0.0.1:{}", addr.port());
        let shutdown = Arc::new(AtomicBool::new(false));
        let token = Arc::new(token);
        let connections = Arc::new(AtomicUsize::new(0));
        let accept = {
            let shutdown = shutdown.clone();
            let token = token.clone();
            let connections = connections.clone();
            std::thread::Builder::new().name("control-api".into()).spawn(move || {
                for stream in listener.incoming() {
                    if shutdown.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(mut stream) = stream else { continue };
                    let accepted = Stamp::now();
                    let tx = tx.clone();
                    let token = token.clone();
                    let shutdown = shutdown.clone();
                    let connections = connections.clone();
                    let _ =
                        std::thread::Builder::new().name("control-conn".into()).spawn(move || {
                            // 线程数有上限：超了就在这条连接上直接回 503
                            if connections.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
                                connections.fetch_sub(1, Ordering::AcqRel);
                                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                                let _ = write_response(
                                    &mut stream,
                                    503,
                                    &json!({ "ok": false, "error": "连接数太多，稍后再试" }),
                                );
                                return;
                            }
                            let _guard = ConnectionGuard(connections);
                            serve(stream, &token, &tx, &shutdown, accepted);
                        });
                }
            })?
        };
        // 发现文件在线程起来之后再写：外部找不到服务等于没起来，写失败就整个撤掉
        let discovery = match discovery {
            Some(path) => {
                let written = write_discovery(
                    &path,
                    &ControlDiscovery {
                        version: DISCOVERY_VERSION,
                        pid,
                        url,
                        token: (*token).clone(),
                        started_at_ms: now_ms(),
                    },
                );
                match written {
                    Ok(()) => Some(path),
                    Err(err) => {
                        shutdown.store(true, Ordering::Relaxed);
                        let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
                        let _ = accept.join();
                        return Err(std::io::Error::new(
                            err.kind(),
                            format!("写控制接口发现文件失败：{err}"),
                        ));
                    }
                }
            }
            None => None,
        };
        Ok(Self { addr, token: (*token).clone(), discovery, pid, shutdown, accept: Some(accept) })
    }

    pub(crate) fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }
}

impl Drop for ControlServerHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        // 叫醒阻塞在 accept 上的线程：连接一次就退出
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        if let Some(path) = self.discovery.take() {
            remove_own_discovery(&path, self.pid, &self.token);
        }
    }
}

/// 只删「pid + token 都还是本实例」的发现文件，避免误删新实例（或另一个实例）的文件。
fn remove_own_discovery(path: &Path, pid: u32, token: &str) {
    let Some(file) = read_discovery(path) else { return };
    if file.pid == pid && constant_time_eq(file.token.as_bytes(), token.as_bytes()) {
        let _ = std::fs::remove_file(path);
    }
}

/// 原子写发现文件：同目录唯一临时名 + 0600（Unix 建文件时就设，不是事后 chmod）+ rename，
/// 失败清理临时文件，不给下一个实例留垃圾。
fn write_discovery(path: &Path, discovery: &ControlDiscovery) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // 同进程同一毫秒内连续重启也可能撞名：再带一个递增序号（create_new 照样兜底）。
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map_or_else(|| "control.json".into(), |n| n.to_string_lossy().into_owned());
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.{}.tmp",
        std::process::id(),
        now_ms(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let body = serde_json::to_vec_pretty(discovery).map_err(std::io::Error::other)?;
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&body)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// 连接占位：线程退出时把计数还回去（含 panic）。
struct ConnectionGuard(Arc<AtomicUsize>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

// ---------- 安全原语 ----------

/// 32 字节随机 Token（64 位十六进制）。取不到系统随机源时退回时间 + 进程号
/// （仍然只在回环地址上用，但这属于不该发生的降级，记一行 stderr）。
pub(crate) fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    if getrandom::fill(&mut bytes).is_err() {
        eprintln!("[control] 系统随机源不可用，Token 强度下降");
        let seed = format!(
            "{}-{}-{}",
            now_ms(),
            std::process::id(),
            std::thread::current().name().unwrap_or("")
        );
        for (i, byte) in seed.as_bytes().iter().cycle().take(32).enumerate() {
            bytes[i] = *byte;
        }
    }
    hex(&bytes)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 常量时间比较（长度不同也算完再回）。
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = u8::from(a.len() != b.len());
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// `Host` 只放行回环名字（可带端口）：挡 DNS rebinding。
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let bare = if let Some(rest) = host.strip_prefix('[') {
        // IPv6：[::1] / [::1]:8080
        match rest.split_once(']') {
            Some((inner, tail)) => {
                if !tail.is_empty() && !tail.starts_with(':') {
                    return false;
                }
                inner
            }
            None => return false,
        }
    } else {
        match host.rsplit_once(':') {
            // 裸 IPv6（::1）没有方括号本身就非法；这里只把「最后一段全是数字」当端口
            Some((head, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
                head
            }
            _ => host.as_str(),
        }
    };
    matches!(bare, "127.0.0.1" | "localhost" | "::1")
}

// ---------- HTTP 解析 ----------

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// 读请求头 + 请求体（按 Content-Length 或 chunked）；超限返回对应状态码。
fn read_request(stream: &TcpStream) -> Result<Request, (u16, String)> {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|err| (400, format!("读取请求失败：{err}")))?;
        if read == 0 {
            return Err((400, "请求为空".into()));
        }
        head.extend_from_slice(&line);
        if head.len() > HEADER_LIMIT {
            return Err((413, "请求头过大".into()));
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut lines = head.split("\r\n").flat_map(|l| l.split('\n'));
    let request_line = lines.next().unwrap_or_default().trim();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_ascii_uppercase();
    let target = parts.next().unwrap_or("/").to_string();
    if method.is_empty() || target.is_empty() {
        return Err((400, "请求行不完整".into()));
    }
    let mut headers = Vec::new();
    for line in lines {
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    // 路径先保留百分号编码，按 `/` 拆完再解 `{id}`（否则 ID 里的 `%2F` 会被拆成两段）
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let path = path.to_string();
    let query = query.to_string();
    let chunked = headers
        .iter()
        .any(|(n, v)| n == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        let mut body = Vec::new();
        loop {
            let mut size_line = Vec::new();
            reader
                .read_until(b'\n', &mut size_line)
                .map_err(|err| (400, format!("读取分块长度失败：{err}")))?;
            let size = String::from_utf8_lossy(&size_line);
            let size = usize::from_str_radix(size.trim().split(';').next().unwrap_or("0"), 16)
                .map_err(|_| (400, "分块长度无效".into()))?;
            if size == 0 {
                // 跳过结尾空行（不支持 trailer）
                let mut end = Vec::new();
                let _ = reader.read_until(b'\n', &mut end);
                break;
            }
            if body.len().saturating_add(size) > BODY_LIMIT {
                return Err((413, "请求体过大".into()));
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader
                .read_exact(&mut body[start..])
                .map_err(|err| (400, format!("读取请求体失败：{err}")))?;
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).map_err(|err| (400, format!("读取请求体失败：{err}")))?;
        }
        body
    } else {
        let len = match headers.iter().find(|(n, _)| n == "content-length") {
            Some((_, value)) => {
                value.parse::<usize>().map_err(|_| (400, "Content-Length 无效".into()))?
            }
            None => 0,
        };
        if len > BODY_LIMIT {
            return Err((413, "请求体过大".into()));
        }
        let mut body = vec![0; len];
        reader.read_exact(&mut body).map_err(|err| (400, format!("读取请求体失败：{err}")))?;
        body
    };
    Ok(Request { method, path, query, headers, body })
}

/// 一次连接：校验 → 路由 → 交给主线程 → 回写。
fn serve(
    mut stream: TcpStream,
    token: &str,
    tx: &futures::channel::mpsc::UnboundedSender<ControlEnvelope>,
    shutdown: &AtomicBool,
    accepted: Stamp,
) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let (status, body) = match handle(stream.try_clone(), token, tx, shutdown, accepted) {
        Ok(response) => (response.status, response.body),
        Err((status, message)) => (status, json!({ "ok": false, "error": message })),
    };
    let _ = write_response(&mut stream, status, &body);
}

fn handle(
    stream: Result<TcpStream, std::io::Error>,
    token: &str,
    tx: &futures::channel::mpsc::UnboundedSender<ControlEnvelope>,
    shutdown: &AtomicBool,
    _accepted: Stamp,
) -> Result<HttpResponse, (u16, String)> {
    let stream = stream.map_err(|err| (400, format!("连接失败：{err}")))?;
    if shutdown.load(Ordering::Relaxed) {
        return Err((503, "控制接口正在关闭".into()));
    }
    let request = read_request(&stream)?;
    // DNS rebinding：只认回环 Host
    match request.header("host") {
        Some(host) if is_loopback_host(host) => {}
        Some(_) => return Err((403, "只接受回环地址访问".into())),
        None => return Err((403, "缺少 Host 头".into())),
    }
    // 鉴权
    let authorized = request
        .header("authorization")
        .and_then(|value| {
            let (scheme, rest) = value.split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then_some(rest.trim())
        })
        .is_some_and(|given| constant_time_eq(given.as_bytes(), token.as_bytes()));
    if !authorized {
        return Err((401, "Token 无效".into()));
    }
    let (action, timeout) = route(&request)?;
    let (reply, answer) = sync_channel(1);
    #[cfg(feature = "parallel-trace")]
    let probe = if matches!(action, ControlAction::Health) {
        ControlProbe::new(_accepted, request.header("x-claudesktop-bench-id"))
    } else {
        ControlProbe::default()
    };
    #[cfg(not(feature = "parallel-trace"))]
    let probe = ControlProbe::default();
    if tx.unbounded_send(ControlEnvelope { action, reply, probe }).is_err() {
        return Err((503, "应用正在退出".into()));
    }
    match answer.recv_timeout(timeout) {
        Ok(response) => Ok(response),
        // 主线程那边已经没了（应用退出 / 控制接口关闭）：这不是超时
        Err(RecvTimeoutError::Disconnected) => Err((503, "应用正在退出".into())),
        Err(RecvTimeoutError::Timeout) => Err((504, "等待应用响应超时".into())),
    }
}

/// 路由：返回动作和最多等多久。wait=false 的动作主线程会立即回。
fn route(request: &Request) -> Result<(ControlAction, Duration), (u16, String)> {
    let method = request.method.as_str();
    let path = request.path.as_str();
    if path == "/v1/health" {
        if method != "GET" {
            return Err((405, "只支持 GET".into()));
        }
        return Ok((ControlAction::Health, REPLY_TIMEOUT));
    }
    if path == "/v1/models" {
        if method != "GET" {
            return Err((405, "只支持 GET".into()));
        }
        return Ok((ControlAction::Models, REPLY_TIMEOUT));
    }
    if path == "/v1/settings" {
        return match method {
            "GET" => Ok((ControlAction::GetSettings, REPLY_TIMEOUT)),
            "PATCH" | "POST" => {
                let req = parse_body::<PatchSettingsRequest>(request)?;
                Ok((ControlAction::PatchSettings(Box::new(req)), REPLY_TIMEOUT))
            }
            _ => Err((405, "只支持 GET / PATCH / POST".into())),
        };
    }
    if path == "/v1/sessions" {
        return match method {
            "GET" => Ok((ControlAction::ListSessions, REPLY_TIMEOUT)),
            "POST" => {
                let req = parse_body::<CreateSessionRequest>(request)?;
                Ok((ControlAction::CreateSession(req), REPLY_TIMEOUT))
            }
            _ => Err((405, "只支持 GET / POST".into())),
        };
    }
    let Some(rest) = path.strip_prefix("/v1/sessions/") else {
        return Err((404, "没有这个接口".into()));
    };
    let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if id.is_empty() {
        return Err((404, "缺少会话标识".into()));
    }
    let id = percent_decode(id);
    if id.is_empty() {
        return Err((404, "缺少会话标识".into()));
    }
    match tail {
        "" => {
            if method != "GET" {
                return Err((405, "只支持 GET".into()));
            }
            let query = parse_query(&request.query);
            let messages = query
                .iter()
                .find(|(k, _)| k == "messages")
                .and_then(|(_, v)| v.parse::<usize>().ok())
                .unwrap_or(0)
                .min(200);
            let load = query
                .iter()
                .find(|(k, _)| k == "load")
                .is_some_and(|(_, v)| matches!(v.as_str(), "1" | "true" | "yes"));
            Ok((ControlAction::GetSession { id, messages, load }, REPLY_TIMEOUT))
        }
        "config" => {
            if !matches!(method, "PATCH" | "POST") {
                return Err((405, "只支持 PATCH / POST".into()));
            }
            let req = parse_body::<SessionConfigRequest>(request)?;
            Ok((ControlAction::ConfigureSession { id, req }, REPLY_TIMEOUT))
        }
        "messages" => {
            if method != "POST" {
                return Err((405, "只支持 POST".into()));
            }
            let req = parse_body::<SendMessageRequest>(request)?;
            if req.text.trim().is_empty() && req.images.is_empty() {
                return Err((400, "text 不能为空".into()));
            }
            let timeout = if req.wait { req.wait_timeout() + REPLY_TIMEOUT } else { REPLY_TIMEOUT };
            Ok((ControlAction::SendMessage { id, req }, timeout))
        }
        "stop" => {
            if method != "POST" {
                return Err((405, "只支持 POST".into()));
            }
            Ok((ControlAction::StopSession { id }, REPLY_TIMEOUT))
        }
        "permission" => {
            if method != "POST" {
                return Err((405, "只支持 POST".into()));
            }
            let req = parse_body::<PermissionRequest>(request)?;
            let timeout = if req.wait { req.wait_timeout() + REPLY_TIMEOUT } else { REPLY_TIMEOUT };
            Ok((ControlAction::Permission { id, req }, timeout))
        }
        "question" => {
            if method != "POST" {
                return Err((405, "只支持 POST".into()));
            }
            let req = parse_body::<QuestionRequest>(request)?;
            let timeout = if req.wait { req.wait_timeout() + REPLY_TIMEOUT } else { REPLY_TIMEOUT };
            Ok((ControlAction::Question { id, req }, timeout))
        }
        "goal" => match method {
            "GET" => Ok((ControlAction::GetGoal { id }, REPLY_TIMEOUT)),
            "POST" => {
                let req = parse_body::<StartGoalRequest>(request)?;
                if req.objective.trim().is_empty() {
                    return Err((400, "objective 不能为空".into()));
                }
                let timeout =
                    if req.wait { req.wait_timeout() + REPLY_TIMEOUT } else { REPLY_TIMEOUT };
                Ok((ControlAction::StartGoal { id, req }, timeout))
            }
            _ => Err((405, "只支持 GET / POST".into())),
        },
        "goal/resume" => {
            if method != "POST" {
                return Err((405, "只支持 POST".into()));
            }
            let req = parse_body::<ResumeGoalRequest>(request)?;
            let timeout = if req.wait { req.wait_timeout() + REPLY_TIMEOUT } else { REPLY_TIMEOUT };
            Ok((ControlAction::ResumeGoal { id, req }, timeout))
        }
        "goal/stop" => {
            if method != "POST" {
                return Err((405, "只支持 POST".into()));
            }
            Ok((ControlAction::StopGoal { id }, REPLY_TIMEOUT))
        }
        _ => Err((404, "没有这个接口".into())),
    }
}

fn parse_body<T: for<'de> Deserialize<'de> + Default>(
    request: &Request,
) -> Result<T, (u16, String)> {
    if request.body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(&request.body)
        .map_err(|err| (400, format!("请求体不是合法 JSON：{err}")))
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(&key.replace('+', " ")), percent_decode(&value.replace('+', " ")))
        })
        .collect()
}

/// 百分号解码（无效转义原样保留）。路径和查询都用它。
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(value) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn write_response(stream: &mut TcpStream, status: u16, body: &Value) -> std::io::Result<()> {
    let body = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n",
        status_text(status),
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&body)
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "claudesktop-control-{name}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 起一个真服务，配一个假主线程：Health 直接回 200，其他动作也回一个可认的 JSON。
    fn fixture(name: &str) -> (ControlServerHandle, PathBuf, std::thread::JoinHandle<()>) {
        let dir = temp_dir(name);
        let path = dir.join("control.json");
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<ControlEnvelope>();
        let worker = std::thread::spawn(move || {
            use futures::StreamExt;
            while let Some(envelope) = futures::executor::block_on(rx.next()) {
                let body = match envelope.action {
                    ControlAction::Health => json!({ "ok": true, "version": DISCOVERY_VERSION }),
                    ControlAction::ListSessions => json!({ "ok": true, "sessions": [] }),
                    _ => json!({ "ok": true }),
                };
                envelope.respond(HttpResponse::ok(body));
            }
        });
        let server = ControlServerHandle::start_on(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            "test-token-0123456789abcdef0123456789abcdef".into(),
            Some(path),
            tx,
        )
        .unwrap();
        (server, dir, worker)
    }

    fn roundtrip(server: &ControlServerHandle, request: &str) -> (u16, serde_json::Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", server.addr.port())).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap();
        (status, serde_json::from_str(body).unwrap())
    }

    fn authorized(server: &ControlServerHandle, method: &str, path: &str, body: &str) -> String {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            server.addr.port(),
            server.token,
            body.len()
        )
    }

    #[test]
    fn token_is_64_hex_chars() {
        let token = generate_token();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(token, generate_token());
    }

    #[test]
    fn constant_time_eq_matches_normal_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
        assert!(!constant_time_eq(b"", b"x"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn host_must_be_loopback() {
        for ok in ["127.0.0.1", "127.0.0.1:5555", "localhost", "LOCALHOST:80", "[::1]", "[::1]:9"] {
            assert!(is_loopback_host(ok), "{ok} 应放行");
        }
        for bad in
            ["evil.example", "evil.example:80", "127.0.0.1.evil.example", "[::2]", "0.0.0.0", "::1"]
        {
            assert!(!is_loopback_host(bad), "{bad} 应拒绝");
        }
    }

    #[test]
    fn percent_decode_keeps_invalid_escapes() {
        assert_eq!(percent_decode("/v1/sessions/a%20b"), "/v1/sessions/a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%E4%B8%AD"), "中");
    }

    #[test]
    fn discovery_is_only_removed_by_its_owner() {
        let dir = temp_dir("discovery");
        let path = dir.join("control.json");
        write_discovery(
            &path,
            &ControlDiscovery {
                version: 1,
                pid: 42,
                url: "http://127.0.0.1:1".into(),
                token: "abc".into(),
                started_at_ms: 1,
            },
        )
        .unwrap();
        // 别的 pid / token：不删
        remove_own_discovery(&path, 43, "abc");
        assert!(path.exists());
        remove_own_discovery(&path, 42, "abd");
        assert!(path.exists());
        remove_own_discovery(&path, 42, "abc");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_token_host_and_big_body() {
        let (server, dir, worker) = fixture("reject");
        // 没 Token
        let request =
            format!("GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", server.addr.port());
        assert_eq!(roundtrip(&server, &request).0, 401);
        // 错 Token + 伪造 Host
        let request =
            "GET /v1/health HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer nope\r\n\r\n";
        assert_eq!(roundtrip(&server, request).0, 403);
        // 正确 Token，但 Host 不是回环
        let request = format!(
            "GET /v1/health HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer {}\r\n\r\n",
            server.token
        );
        assert_eq!(roundtrip(&server, &request).0, 403);
        // 超长 Content-Length
        let request = format!(
            "POST /v1/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n\
             Content-Length: {}\r\n\r\n",
            server.addr.port(),
            server.token,
            BODY_LIMIT + 1
        );
        assert_eq!(roundtrip(&server, &request).0, 413);
        drop(server);
        worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serves_health_and_sessions_over_loopback() {
        let (server, dir, worker) = fixture("serve");
        let request = authorized(&server, "GET", "/v1/health", "");
        let (status, body) = roundtrip(&server, &request);
        assert_eq!(status, 200);
        assert_eq!(body["ok"], true);
        let request = authorized(&server, "GET", "/v1/sessions", "");
        assert_eq!(roundtrip(&server, &request).0, 200);
        // 未知路由
        let request = authorized(&server, "GET", "/v1/nope", "");
        assert_eq!(roundtrip(&server, &request).0, 404);
        // 方法不对
        let request = authorized(&server, "GET", "/v1/sessions/x/stop", "");
        assert_eq!(roundtrip(&server, &request).0, 405);
        drop(server);
        worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_cleans_discovery_and_stops_listening() {
        let (server, dir, worker) = fixture("drop");
        let path = dir.join("control.json");
        assert!(path.exists());
        let port = server.addr.port();
        let token = server.token.to_string();
        drop(server);
        assert!(!path.exists());
        // 端口已经关了（连接失败或被 accept 立刻丢弃都可以接受，关键是别挂住）
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(200),
        );
        worker.join().unwrap();
        assert!(!token.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn request(method: &str, path: &str, body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            query: String::new(),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    /// 路径先按 `/` 拆段、再解 `{id}`：ID 里的 `%2F` 不会被当成路径分隔符。
    #[test]
    fn route_decodes_the_id_after_splitting() {
        let (action, _) =
            route(&request("POST", "/v1/sessions/a%2Fb/messages", r#"{"text":"hi"}"#)).unwrap();
        match action {
            ControlAction::SendMessage { id, .. } => assert_eq!(id, "a/b"),
            _ => panic!("应该是发消息"),
        }
        match route(&request("GET", "/v1/sessions/a%2Fb", "")).unwrap().0 {
            ControlAction::GetSession { id, .. } => assert_eq!(id, "a/b"),
            _ => panic!("应该是读会话"),
        }
    }

    #[test]
    fn rejects_malformed_content_length() {
        let (server, dir, worker) = fixture("content-length");
        let request = format!(
            "POST /v1/sessions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n\
             Content-Length: abc\r\n\r\n",
            server.addr.port(),
            server.token
        );
        assert_eq!(roundtrip(&server, &request).0, 400);
        drop(server);
        worker.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn routes_models_settings_config_and_goal_endpoints() {
        assert!(matches!(
            route(&request("GET", "/v1/models", "")).unwrap().0,
            ControlAction::Models
        ));
        assert_eq!(route(&request("POST", "/v1/models", "")).err().map(|(s, _)| s), Some(405));

        assert!(matches!(
            route(&request("GET", "/v1/settings", "")).unwrap().0,
            ControlAction::GetSettings
        ));
        match route(&request(
            "PATCH",
            "/v1/settings",
            r#"{"default_thinking":null,"max_steps":80}"#,
        ))
        .unwrap()
        .0
        {
            ControlAction::PatchSettings(req) => {
                assert_eq!(req.default_thinking, Some(None));
                assert_eq!(req.subagent_thinking, None);
                assert_eq!(req.max_steps, Some(80));
            }
            _ => panic!("应该是 PatchSettings"),
        }
        // 未知字段（例如拼错字段名或尝试改 api_key）必须直接报 400
        assert_eq!(
            route(&request("PATCH", "/v1/settings", r#"{"api_key":"secret"}"#))
                .err()
                .map(|(s, _)| s),
            Some(400)
        );

        match route(&request(
            "PATCH",
            "/v1/sessions/active/config",
            r#"{"profile":"magpie","model":"claude-sonnet-4-5","thinking":"high"}"#,
        ))
        .unwrap()
        .0
        {
            ControlAction::ConfigureSession { id, req } => {
                assert_eq!(id, "active");
                assert_eq!(req.profile, Some(ProfileSelector::Name("magpie".into())));
                assert_eq!(req.model.as_deref(), Some("claude-sonnet-4-5"));
                assert_eq!(req.thinking, Some(Some("high".into())));
            }
            _ => panic!("应该是 ConfigureSession"),
        }
        // 显式传 null 清除思考档位，区别于不传字段
        match route(&request("POST", "/v1/sessions/7/config", r#"{"thinking":null}"#)).unwrap().0 {
            ControlAction::ConfigureSession { id, req } => {
                assert_eq!(id, "7");
                assert_eq!(req.thinking, Some(None));
            }
            _ => panic!("应该是 ConfigureSession"),
        }

        assert!(matches!(
            route(&request("GET", "/v1/sessions/a%2Fb/goal", "")).unwrap().0,
            ControlAction::GetGoal { id } if id == "a/b"
        ));
        assert_eq!(
            route(&request("POST", "/v1/sessions/active/goal", r#"{"objective":"   "}"#))
                .err()
                .map(|(s, _)| s),
            Some(400)
        );
        match route(&request(
            "POST",
            "/v1/sessions/active/goal",
            r#"{"objective":"跑完所有测试","wait":true,"timeout_ms":60000}"#,
        ))
        .unwrap()
        {
            (ControlAction::StartGoal { id, req }, timeout) => {
                assert_eq!(id, "active");
                assert_eq!(req.objective, "跑完所有测试");
                assert!(req.wait);
                assert_eq!(timeout, Duration::from_secs(60) + REPLY_TIMEOUT);
            }
            _ => panic!("应该是 StartGoal"),
        }
        assert!(matches!(
            route(&request("POST", "/v1/sessions/active/goal/resume", r#"{"wait":true}"#))
                .unwrap()
                .0,
            ControlAction::ResumeGoal { id, req } if id == "active" && req.wait
        ));
        assert!(matches!(
            route(&request("POST", "/v1/sessions/active/goal/stop", "")).unwrap().0,
            ControlAction::StopGoal { id } if id == "active"
        ));
    }
}
