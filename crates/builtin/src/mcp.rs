//! MCP（Model Context Protocol）客户端：让自研内核调用外部工具服务器提供的工具。
//!
//! - 配置：数据目录的 `mcp.json`，格式同 Claude Code 的 `.mcp.json`
//!   （`{"mcpServers": {"名字": {"command", "args", "env", "disabled"}}}`；远程服务写
//!   `{"type": "http" | "sse", "url", "headers"}`）。字符串里的 `${VAR}` / `${VAR:-默认值}` 换成环境变量。
//! - 本地服务一个子进程，stdio 上换行分隔的 JSON-RPC 2.0；远程服务走 HTTP（见 `mcp_http`）。
//!   都是 `initialize` → `notifications/initialized` → `tools/list`；服务器说工具变了
//!   （`notifications/tools/list_changed`）就重新列。
//! - 连上过的服务断了（进程退出、事件流断、会话过期）按 [`RECONNECT_DELAYS`] 退避自动重连；
//!   一开始就没连上的不自动重试，设置页每个服务旁有「重新连接」。
//! - 工具以 `mcp__<服务器>__<工具>` 的名字交给模型（和 Claude Code 一致）；调用走内核的权限流程，
//!   「总是允许」记成 `mcp:<服务器>:<工具>`。服务器标了只读（`readOnlyHint`）的工具 Plan 模式下也能用。
//! - 状态（连接中 / 已连接 N 个工具 / 按需连接 / 失败原因）变了就整份经回调上报，界面在设置页显示。
//! - 工具定义按配置指纹缓存；启动命中缓存时不连接，首次调用再连，空闲 10 分钟后断开。

use crate::mcp_http::{self, Http, Sink};
use crate::provider::ToolSpec;
use crate::tools::{OutputImage, ToolOutput};
use claudesktop_core::{McpServerView, McpState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::{Duration, Instant};

/// 握手要等多久（`npx` 第一次跑要下载包，给宽一点）
const INIT_TIMEOUT: Duration = Duration::from_secs(60);
/// 列工具要等多久
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// 一次工具调用最长等多久（用户随时可以停）
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
const IDLE_RECLAIM: Duration = Duration::from_secs(10 * 60);
/// 回给模型的工具结果最多这么多字符
const OUTPUT_MAX_CHARS: usize = 30_000;
/// 一张工具结果图片的上限（base64 字符数，约 768KB 原始字节）：超出的丢掉留一行占位
const IMAGE_MAX_B64: usize = 1_048_576;
/// 一次工具结果最多带几张图（每张按 ~1500 token 计，成本可控）
const IMAGES_MAX: usize = 4;
/// 失败原因里带上服务器 stderr 的开头和结尾各几行（报错通常在开头，退出原因在结尾）
const STDERR_LINES: usize = 4;
/// 写进请求的协议版本（服务器回它支持的版本，不一致也照常用：只用到最基本的几个方法）
pub(crate) const PROTOCOL_VERSION: &str = "2025-06-18";
/// 连上过的服务断了之后，第几次重连前等多久；都失败就停在「没连上」
pub const RECONNECT_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// 交给模型的工具名前缀
const TOOL_PREFIX: &str = "mcp__";

/// `mcp.json` 不存在时「编辑配置文件」写进去的模板。
pub const CONFIG_TEMPLATE: &str = r#"{
  "mcpServers": {
    "example": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-everything"],
      "env": {},
      "disabled": true
    },
    "remote-example": {
      "type": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer ${EXAMPLE_TOKEN}" },
      "disabled": true
    }
  }
}
"#;

/// 怎么连服务器。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Transport {
    /// 本地命令，stdio
    #[default]
    Stdio,
    /// Streamable HTTP
    Http,
    /// 旧版 HTTP + SSE
    Sse,
}

/// 一个服务器的配置。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerConfig {
    pub name: String,
    pub transport: Transport,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// 远程服务的地址和请求头
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub disabled: bool,
    /// 配置了但用不了的原因（缺 command / url、不认识的 type）
    pub unsupported: Option<String>,
    /// 来自哪个插件；None = mcp.json
    pub plugin: Option<String>,
    /// 插件版本等缓存失效依据；不进界面，不写进 mcp.json
    pub cache_salt: String,
    /// OAuth 配置（`mcp.json` 里的 `"oauth"`，可省）
    pub oauth: crate::mcp_oauth::OAuthConfig,
}

impl ServerConfig {
    /// 插件提供的服务（本地命令或远程）；远程的地址和请求头里的 `${VAR}` 照样换成环境变量。
    pub fn from_plugin(plugin: &str, s: &claudesktop_core::plugin::PluginMcpServer) -> Self {
        let env = |key: &str| std::env::var(key).ok();
        let transport = match (s.url.is_empty(), s.sse) {
            (true, _) => Transport::Stdio,
            (false, false) => Transport::Http,
            (false, true) => Transport::Sse,
        };
        Self {
            name: s.name.clone(),
            transport,
            command: s.command.clone(),
            args: s.args.clone(),
            env: s.env.clone(),
            url: expand(&s.url, &env),
            headers: s.headers.iter().map(|(k, v)| (k.clone(), expand(v, &env))).collect(),
            plugin: Some(plugin.to_string()),
            ..Self::default()
        }
    }
}

/// 读 `mcp.json`：文件不存在 = 没有服务器；格式不对返回原因。
pub fn load_config(path: &Path) -> Result<Vec<ServerConfig>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("读不了 {}：{e}", path.display())),
    };
    parse_config(&text)
}

/// 往 `mcp.json` 里加一个服务器（设置页「推荐」一键添加）：文件不存在就新建；同名的已经有了不覆盖。
pub fn add_server(path: &Path, name: &str, entry: Value) -> Result<(), String> {
    edit_config(path, |servers| {
        if servers.contains_key(name) {
            return Err(format!("mcp.json 里已经有 {name} 了"));
        }
        servers.insert(name.to_string(), entry);
        Ok(())
    })
}

/// 从 `mcp.json` 删掉一个服务器。
pub fn remove_server(path: &Path, name: &str) -> Result<(), String> {
    edit_config(path, |servers| {
        servers.remove(name).map(drop).ok_or_else(|| format!("mcp.json 里没有 {name}"))
    })
}

/// 打开 / 关掉一个服务器（`"disabled": true`）。
pub fn set_server_disabled(path: &Path, name: &str, disabled: bool) -> Result<(), String> {
    edit_config(path, |servers| {
        let entry = servers
            .get_mut(name)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("mcp.json 里没有 {name}"))?;
        if disabled {
            entry.insert("disabled".into(), Value::Bool(true));
        } else {
            entry.remove("disabled");
        }
        Ok(())
    })
}

/// 读出 `mcpServers` 改一下再写回（键的顺序不变）；文件格式不对就不动它。
fn edit_config(
    path: &Path,
    change: impl FnOnce(&mut serde_json::Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    let mut root: Value = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("mcp.json 格式不对：{}", claudesktop_core::json_error_text(&e)))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(format!("读不了 {}：{e}", path.display())),
    };
    let Some(object) = root.as_object_mut() else {
        return Err("mcp.json 应该是一个 JSON 对象".into());
    };
    let servers = object.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
    let Some(servers) = servers.as_object_mut() else {
        return Err("mcp.json 里的 \"mcpServers\" 应该是对象".into());
    };
    change(servers)?;
    let text = serde_json::to_string_pretty(&root).unwrap_or_default() + "\n";
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("写不了 {}：{e}", path.display()))
}

fn parse_config(text: &str) -> Result<Vec<ServerConfig>, String> {
    let root: Value = serde_json::from_str(text)
        .map_err(|e| format!("mcp.json 格式不对：{}", claudesktop_core::json_error_text(&e)))?;
    let Some(servers) = root.get("mcpServers").and_then(Value::as_object) else {
        return Err("mcp.json 里缺少 \"mcpServers\" 对象".into());
    };
    let env = |key: &str| std::env::var(key).ok();
    Ok(servers
        .iter()
        .map(|(name, s)| {
            let text =
                |key: &str| expand(s.get(key).and_then(Value::as_str).unwrap_or_default(), &env);
            let map = |key: &str| -> BTreeMap<String, String> {
                s.get(key)
                    .and_then(Value::as_object)
                    .map(|m| {
                        m.iter()
                            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), expand(v, &env))))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let command = text("command");
            let url = text("url");
            // 没写 type 时：有 url 是远程（Streamable HTTP），否则本地命令
            let (transport, unsupported) = match text("type").as_str() {
                "" if !url.is_empty() => (Transport::Http, None),
                "" | "stdio" => (Transport::Stdio, None),
                "http" | "streamable-http" => (Transport::Http, None),
                "sse" => (Transport::Sse, None),
                other => (Transport::Stdio, Some(format!("不认识的 \"type\": {other}"))),
            };
            let unsupported = unsupported.or_else(|| match transport {
                Transport::Stdio if command.trim().is_empty() => Some("缺少 \"command\"".into()),
                Transport::Http | Transport::Sse
                    if !url.starts_with("http://") && !url.starts_with("https://") =>
                {
                    Some("\"url\" 要以 http:// 或 https:// 开头".into())
                }
                _ => None,
            });
            ServerConfig {
                name: name.clone(),
                transport,
                command,
                args: s
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str()).map(|v| expand(v, &env)).collect())
                    .unwrap_or_default(),
                env: map("env"),
                url,
                headers: map("headers"),
                disabled: s.get("disabled").and_then(Value::as_bool).unwrap_or(false),
                unsupported,
                plugin: None,
                cache_salt: String::new(),
                oauth: oauth_config(s.get("oauth"), &env),
            }
        })
        .collect())
}

/// 读 `"oauth"` 那一段：`client_id` / `callback_port` / `scope` 都可省。
fn oauth_config(
    value: Option<&Value>,
    env: &dyn Fn(&str) -> Option<String>,
) -> crate::mcp_oauth::OAuthConfig {
    let Some(v) = value.filter(|v| v.is_object()) else {
        return crate::mcp_oauth::OAuthConfig::default();
    };
    let text = |key: &str| {
        v.get(key).and_then(Value::as_str).map(|s| expand(s, env)).filter(|s| !s.trim().is_empty())
    };
    crate::mcp_oauth::OAuthConfig {
        client_id: text("client_id"),
        // 端口写 0 等于不固定：交给系统挑
        callback_port: v
            .get("callback_port")
            .and_then(Value::as_u64)
            .map(|p| p as u16)
            .filter(|p| *p > 0),
        scope: text("scope"),
    }
}

/// `${VAR}` / `${VAR:-默认值}` 换成环境变量（没有这个变量时换成默认值或空串），同 Claude Code。
fn expand(text: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start..].find('}') else { break };
        out.push_str(&rest[..start]);
        let inner = &rest[start + 2..start + len];
        let (name, default) = inner.split_once(":-").unwrap_or((inner, ""));
        out.push_str(&env(name).unwrap_or_else(|| default.to_string()));
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out
}

/// 服务器提供的一个工具。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// 服务器标了只读（`annotations.readOnlyHint`）：Plan 模式下也给模型
    pub read_only: bool,
}

/// 交给模型的函数名：`mcp__<服务器>__<工具>`，非 `[A-Za-z0-9_-]` 的字符换成 `_`，最长 64（OpenAI 的限制）。
pub fn function_name(server: &str, tool: &str) -> String {
    format!("{TOOL_PREFIX}{server}__{tool}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(64)
        .collect()
}

/// 这个工具名是不是 MCP 工具。
pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with(TOOL_PREFIX)
}

struct RegisteredTool {
    name: String,
    description: String,
    read_only: bool,
    spec: ToolSpec,
}

impl RegisteredTool {
    fn new(server: &str, tool: McpTool) -> Self {
        let mut spec = json!({
            "type": "function",
            "function": {
                "name": function_name(server, &tool.name),
                "description": format!("[MCP 服务器 {server}] {}", tool.description),
            },
        });
        spec["function"]["parameters"] = tool.input_schema;
        Self {
            name: tool.name,
            description: tool.description,
            read_only: tool.read_only,
            spec: spec.into(),
        }
    }

    fn cached(&self) -> McpTool {
        McpTool {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.spec["function"]["parameters"].clone(),
            read_only: self.read_only,
        }
    }
}

struct Server {
    config: ServerConfig,
    state: Mutex<McpState>,
    tools: Mutex<Vec<RegisteredTool>>,
    client: Mutex<Option<Arc<Client>>>,
    last_used: Mutex<Instant>,
    active_calls: AtomicUsize,
}

struct ActiveCall<'a>(&'a AtomicUsize);

impl Drop for ActiveCall<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Serialize, Deserialize)]
struct CachedTools {
    fingerprint: String,
    tools: Vec<McpTool>,
}

#[derive(Default, Serialize, Deserialize)]
struct ToolsCache {
    servers: HashMap<String, CachedTools>,
}

fn fingerprint(config: &ServerConfig) -> String {
    format!("{:x}", Sha256::digest(format!("{config:?}").as_bytes()))
}

type StatusSink = Arc<dyn Fn(Vec<McpServerView>) + Send + Sync>;

/// 全部 MCP 服务器。内核持有一个，所有会话共用。
pub struct McpHub {
    config_path: Option<PathBuf>,
    cwd: PathBuf,
    on_status: StatusSink,
    servers: Mutex<Vec<Arc<Server>>>,
    /// 启用的插件带来的服务，和 mcp.json 里的一起连
    extra: Mutex<Vec<ServerConfig>>,
    /// 每次重新加载 +1；旧一代的连接线程连上了也不再上报
    generation: AtomicU64,
    cache_path: Option<PathBuf>,
    cache_write: Mutex<()>,
}

impl McpHub {
    pub fn new(
        config_path: Option<PathBuf>,
        cwd: PathBuf,
        on_status: impl Fn(Vec<McpServerView>) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let cache_path =
            config_path.as_deref().and_then(Path::parent).map(|dir| dir.join("mcp-tools.json"));
        Arc::new(Self {
            config_path,
            cwd,
            on_status: Arc::new(on_status),
            servers: Mutex::new(Vec::new()),
            extra: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
            cache_path,
            cache_write: Mutex::new(()),
        })
    }

    /// 换插件带来的服务；和原来一样返回 false（不用重连）。
    pub fn set_extra(&self, servers: Vec<ServerConfig>) -> bool {
        let mut extra = self.extra.lock().unwrap();
        if *extra == servers {
            return false;
        }
        *extra = servers;
        true
    }

    /// 手动刷新：重新读配置并真实重连全部启用的服务器。
    pub fn reload(self: &Arc<Self>) {
        self.reload_inner(false);
    }

    /// 内核启动：命中有效工具缓存的服务器先进入按需连接，不启动进程。
    pub fn reload_lazy(self: &Arc<Self>) {
        self.reload_inner(true);
    }

    fn reload_inner(self: &Arc<Self>, lazy: bool) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let configs = match &self.config_path {
            Some(path) => load_config(path),
            None => Ok(Vec::new()),
        };
        // 插件的服务接在后面；和 mcp.json 里的重名就不连（工具名会撞）
        let configs = configs.map(|mut configs| {
            for mut server in self.extra.lock().unwrap().iter().cloned() {
                if configs.iter().any(|c| c.name == server.name) {
                    server.unsupported = Some("和已有的 MCP 服务重名，没有连接".into());
                }
                configs.push(server);
            }
            configs
        });
        let cache = self.cache_path.as_deref().and_then(|path| {
            std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<ToolsCache>(&bytes).ok())
        });
        let servers: Vec<Arc<Server>> = match configs {
            Ok(configs) => configs
                .into_iter()
                .map(|config| {
                    let cached = lazy
                        .then(|| cache.as_ref()?.servers.get(&config.name))
                        .flatten()
                        .filter(|c| c.fingerprint == fingerprint(&config))
                        .map(|c| c.tools.clone());
                    let (state, tools) = match (&config.unsupported, config.disabled, cached) {
                        (Some(reason), _, _) => (McpState::Failed(reason.clone()), Vec::new()),
                        (None, true, _) => (McpState::Disabled, Vec::new()),
                        (None, false, Some(tools)) => (McpState::Idle, tools),
                        (None, false, None) => (McpState::Connecting, Vec::new()),
                    };
                    let tools = tools
                        .into_iter()
                        .map(|tool| RegisteredTool::new(&config.name, tool))
                        .collect();
                    Arc::new(Server {
                        config,
                        state: Mutex::new(state),
                        tools: Mutex::new(tools),
                        client: Mutex::new(None),
                        last_used: Mutex::new(Instant::now()),
                        active_calls: AtomicUsize::new(0),
                    })
                })
                .collect(),
            // 配置文件本身坏了：显示成一个失败的「服务器」，原因写清楚
            Err(reason) => vec![Arc::new(Server {
                config: ServerConfig {
                    name: "mcp.json".into(),
                    unsupported: Some(reason.clone()),
                    ..ServerConfig::default()
                },
                state: Mutex::new(McpState::Failed(reason)),
                tools: Mutex::new(Vec::new()),
                client: Mutex::new(None),
                last_used: Mutex::new(Instant::now()),
                active_calls: AtomicUsize::new(0),
            })],
        };
        // 旧连接在这里随 Server 一起释放（Client 的 Drop 结束子进程）
        let old = std::mem::replace(&mut *self.servers.lock().unwrap(), servers.clone());
        for server in old {
            server.client.lock().unwrap().take();
        }
        self.report();
        for server in servers {
            if *server.state.lock().unwrap() != McpState::Connecting {
                continue;
            }
            let hub = Arc::downgrade(self);
            let _ = std::thread::Builder::new()
                .name(format!("mcp-{}", server.config.name))
                .spawn(move || connect(hub, server, generation));
        }
    }

    /// 断开全部服务器（内核关闭时）。
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        for server in std::mem::take(&mut *self.servers.lock().unwrap()) {
            server.client.lock().unwrap().take();
        }
    }

    /// 重连一个没连上的服务（设置页的「重新连接」）；配置本身有问题、已禁用或已连上的不动。
    pub fn reconnect(self: &Arc<Self>, name: &str) {
        let server = self.servers.lock().unwrap().iter().find(|s| s.config.name == name).cloned();
        let Some(server) = server else { return };
        {
            let mut state = server.state.lock().unwrap();
            let stuck = matches!(
                *state,
                McpState::Idle
                    | McpState::Failed(_)
                    | McpState::Reconnecting(_)
                    | McpState::NeedsAuth { .. }
            );
            if !stuck || server.config.unsupported.is_some() || server.config.disabled {
                return;
            }
            *state = McpState::Connecting;
        }
        self.report();
        let generation = self.generation.load(Ordering::SeqCst);
        let hub = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name(format!("mcp-{}", server.config.name))
            .spawn(move || connect(hub, server, generation));
    }

    /// 清除一个远程服务的登录状态（设置页的「清除登录状态」）：删掉存着的 OAuth 令牌 →
    /// 断开现在的连接、状态回到「没连上」→ 再重连一次（没有令牌了，服务器要授权就会重新走到
    /// 「需要登录」，推一个新的授权地址）。
    ///
    /// 本地命令（stdio）、配置本身用不了的、本来就没存令牌的都返回原因，界面用提示消息报出来。
    pub fn clear_auth(self: &Arc<Self>, name: &str) -> Result<(), String> {
        let server = self.servers.lock().unwrap().iter().find(|s| s.config.name == name).cloned();
        let Some(server) = server else {
            return Err(format!("没有叫「{name}」的 MCP 服务"));
        };
        if server.config.transport == Transport::Stdio {
            return Err("本地命令没有登录状态".into());
        }
        if let Some(reason) = &server.config.unsupported {
            return Err(reason.clone());
        }
        if !crate::mcp_oauth::has_token(&server.config.url) {
            return Err("没有存着的登录状态".into());
        }
        // 1. 删令牌文件（按服务器地址存的那份）
        crate::mcp_oauth::forget(&server.config.url);
        // 2. 先改状态再断开旧连接：`Client` 释放时若触发 `on_exit`，那时状态已不是「已连接」，
        //    不会另起一条退避重连和新连接抢
        {
            let mut state = server.state.lock().unwrap();
            // 停用的保持「已停用」：清令牌不该把它显示成连不上
            *state = if server.config.disabled {
                McpState::Disabled
            } else {
                McpState::Failed("已经清除了登录状态，重新连接会要求你重新登录".into())
            };
        }
        server.client.lock().unwrap().take();
        server.tools.lock().unwrap().clear();
        self.report();
        // 3. 重连（可能正连着，那是用刚删掉的令牌建的；停用的由 reconnect 自己跳过）
        self.reconnect(name);
        Ok(())
    }

    fn save_cached_tools(&self, server: &Server) {
        let Some(path) = &self.cache_path else { return };
        let _guard = self.cache_write.lock().unwrap();
        let mut cache = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ToolsCache>(&bytes).ok())
            .unwrap_or_default();
        cache.servers.insert(
            server.config.name.clone(),
            CachedTools {
                fingerprint: fingerprint(&server.config),
                tools: server.tools.lock().unwrap().iter().map(RegisteredTool::cached).collect(),
            },
        );
        let Some(parent) = path.parent() else { return };
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
        let tmp = path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec(&cache)
            && std::fs::write(&tmp, bytes).is_ok()
        {
            let _ = std::fs::rename(tmp, path);
        }
    }

    /// 断开十分钟未使用的 MCP；缓存的工具定义保留，下次调用自动重连。
    pub fn reclaim_idle(&self) {
        let mut changed = false;
        for server in self.servers.lock().unwrap().iter() {
            if server.active_calls.load(Ordering::SeqCst) != 0
                || server.last_used.lock().unwrap().elapsed() < IDLE_RECLAIM
            {
                continue;
            }
            let mut state = server.state.lock().unwrap();
            if *state != McpState::Ready {
                continue;
            }
            *state = McpState::Idle;
            drop(state);
            server.client.lock().unwrap().take();
            changed = true;
            if std::env::var("CLAUDESKTOP_BENCH_STARTUP").is_ok() {
                eprintln!("[perf] idle_reclaim:mcp:{}", server.config.name);
            }
        }
        if changed {
            self.report();
        }
    }

    fn report(&self) {
        (self.on_status)(self.status());
    }

    /// 各服务器现在的状态（配置里的顺序）。
    pub fn status(&self) -> Vec<McpServerView> {
        self.servers
            .lock()
            .unwrap()
            .iter()
            .map(|s| {
                let state = s.state.lock().unwrap().clone();
                McpServerView {
                    name: s.config.name.clone(),
                    retry: matches!(
                        state,
                        McpState::Failed(_)
                            | McpState::Reconnecting(_)
                            | McpState::NeedsAuth { .. }
                    ) && s.config.unsupported.is_none(),
                    state,
                    tools: s.tools.lock().unwrap().len(),
                    plugin: s.config.plugin.clone(),
                    url: (s.config.transport != Transport::Stdio).then(|| s.config.url.clone()),
                    // 远程服务存着 OAuth 令牌时界面给「清除登录状态」；本地命令没有这一说
                    has_auth: s.config.transport != Transport::Stdio
                        && s.config.unsupported.is_none()
                        && crate::mcp_oauth::has_token(&s.config.url),
                }
            })
            .collect()
    }

    /// 交给模型的工具定义（OpenAI `tools` 格式）；`writable = false`（Plan 模式）只给只读的；
    /// `exclude` 是这个项目停用的服务器名（项目级配置 `mcpDisabled`），它们的工具不给。
    pub fn specs(&self, writable: bool, exclude: &[String]) -> Vec<ToolSpec> {
        self.specs_for(writable, exclude, |_| true)
    }

    pub fn specs_for(
        &self,
        writable: bool,
        exclude: &[String],
        mut include: impl FnMut(&str) -> bool,
    ) -> Vec<ToolSpec> {
        self.select(writable, exclude, |tool| {
            include(tool.spec["function"]["name"].as_str().unwrap_or_default())
                .then(|| tool.spec.clone())
        })
    }

    pub fn descriptions(&self, writable: bool, exclude: &[String]) -> Vec<(String, String)> {
        self.select(writable, exclude, |tool| {
            Some((
                tool.spec["function"]["name"].as_str().unwrap_or_default().to_string(),
                tool.spec["function"]["description"].as_str().unwrap_or_default().to_string(),
            ))
        })
    }

    fn select<T>(
        &self,
        writable: bool,
        exclude: &[String],
        mut choose: impl FnMut(&RegisteredTool) -> Option<T>,
    ) -> Vec<T> {
        let mut selected = Vec::new();
        for server in self.servers.lock().unwrap().iter() {
            if !matches!(
                *server.state.lock().unwrap(),
                McpState::Ready | McpState::Idle | McpState::Connecting
            ) || exclude.iter().any(|name| name == &server.config.name)
            {
                continue;
            }
            for tool in
                server.tools.lock().unwrap().iter().filter(|tool| writable || tool.read_only)
            {
                if let Some(value) = choose(tool) {
                    selected.push(value);
                }
            }
        }
        selected
    }

    /// 函数名 → (服务器名, 原工具名, 只读标记)。
    pub fn lookup(&self, function: &str) -> Option<(String, String, bool)> {
        self.servers.lock().unwrap().iter().find_map(|server| {
            server.tools.lock().unwrap().iter().find_map(|tool| {
                (tool.spec["function"]["name"] == function)
                    .then(|| (server.config.name.clone(), tool.name.clone(), tool.read_only))
            })
        })
    }

    fn ensure_client(
        self: &Arc<Self>,
        server: &Arc<Server>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<Client>, String> {
        if let Some(client) = server.client.lock().unwrap().clone() {
            return Ok(client);
        }
        let mut state_guard = server.state.lock().unwrap();
        let lazy = *state_guard == McpState::Idle;
        if lazy {
            *state_guard = McpState::Connecting;
        }
        let state = state_guard.clone();
        drop(state_guard);
        if lazy {
            self.report();
            let started_at = Instant::now();
            let result =
                establish(&Arc::downgrade(self), server, self.generation.load(Ordering::SeqCst));
            match result {
                Ok((client, tools)) => {
                    if std::env::var("CLAUDESKTOP_BENCH_STARTUP").is_ok() {
                        eprintln!(
                            "[perf] mcp_lazy_connect:{}: {:.2} ms",
                            server.config.name,
                            started_at.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                    server.ready(client.clone(), tools);
                    self.save_cached_tools(server);
                    self.report();
                    return Ok(client);
                }
                Err(reason) => {
                    *server.state.lock().unwrap() = McpState::Failed(reason.clone());
                    self.report();
                    return Err(reason);
                }
            }
        }
        if state == McpState::Connecting {
            let started_at = Instant::now();
            while started_at.elapsed() < INIT_TIMEOUT {
                if stopped() {
                    return Err("已中断".into());
                }
                if let Some(client) = server.client.lock().unwrap().clone() {
                    return Ok(client);
                }
                if *server.state.lock().unwrap() != McpState::Connecting {
                    return Err("服务器没连上".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            return Err("等待服务器连接超时".into());
        }
        Err("服务器没连上".into())
    }

    /// 调用一个工具；按需连接会先建立连接，`stopped` 为真时放弃等待。
    pub fn call(
        self: &Arc<Self>,
        server: &str,
        tool: &str,
        arguments: Value,
        stopped: &dyn Fn() -> bool,
    ) -> ToolOutput {
        let server = self.servers.lock().unwrap().iter().find(|s| s.config.name == server).cloned();
        let Some(server) = server else {
            return ToolOutput::fail("unknown MCP server", "没有这个服务器");
        };
        server.active_calls.fetch_add(1, Ordering::SeqCst);
        let _active = ActiveCall(&server.active_calls);
        *server.last_used.lock().unwrap() = Instant::now();
        let client = match self.ensure_client(&server, stopped) {
            Ok(client) => client,
            Err(err) if stopped() => {
                return ToolOutput::fail(format!("cancelled: {err}"), "已中断");
            }
            Err(err) => return ToolOutput::fail(format!("MCP error: {err}"), short(&err, 40)),
        };
        let params = json!({ "name": tool, "arguments": arguments });
        let result = client.request("tools/call", params, CALL_TIMEOUT, stopped);
        *server.last_used.lock().unwrap() = Instant::now();
        match result {
            Ok(result) => render_result(&result),
            Err(e) if stopped() => ToolOutput::fail(format!("cancelled: {e}"), "已中断"),
            Err(e) => ToolOutput::fail(format!("MCP error: {e}"), short(&e, 40)),
        }
    }
}

impl Drop for McpHub {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 后台连接一个服务器，成功 / 失败都上报（已经换代的不报）。一开始就没连上的不自动重试。
fn connect(hub: Weak<McpHub>, server: Arc<Server>, generation: u64) {
    let started_at = Instant::now();
    let result = establish(&hub, &server, generation);
    let Some(hub) = hub.upgrade() else {
        return;
    };
    if hub.generation.load(Ordering::SeqCst) != generation {
        return;
    }
    match &result {
        Ok((_, tools)) if std::env::var("CLAUDESKTOP_BENCH_STARTUP").is_ok() => eprintln!(
            "[perf] mcp_connect:{}: {:.2} ms ({} tools)",
            server.config.name,
            started_at.elapsed().as_secs_f64() * 1000.0,
            tools.len()
        ),
        _ => {}
    }
    match result {
        Ok((client, tools)) => {
            server.ready(client, tools);
            hub.save_cached_tools(&server);
        }
        Err(reason) => *server.state.lock().unwrap() = McpState::Failed(reason),
    }
    hub.report();
}

/// 连上过的服务断了：按 [`RECONNECT_DELAYS`] 退避重连，期间状态是「重连中」；都失败就停在「没连上」。
fn reconnect(hub: Weak<McpHub>, server: Arc<Server>, generation: u64, mut reason: String) {
    let current = |hub: &McpHub| hub.generation.load(Ordering::SeqCst) == generation;
    for (attempt, delay) in RECONNECT_DELAYS.iter().enumerate() {
        {
            let Some(hub) = hub.upgrade().filter(|h| current(h)) else { return };
            *server.state.lock().unwrap() = McpState::Reconnecting(format!(
                "{reason}\n{} 秒后第 {} 次重连",
                delay.as_secs(),
                attempt + 1
            ));
            hub.report();
        }
        std::thread::sleep(*delay);
        if hub.upgrade().is_none_or(|h| !current(&h)) {
            return;
        }
        // 期间点了「重新连接」或重新加载，已经有人在连
        if *server.state.lock().unwrap() == McpState::Connecting {
            return;
        }
        match establish(&hub, &server, generation) {
            Ok((client, tools)) => {
                let Some(hub) = hub.upgrade().filter(|h| current(h)) else { return };
                server.ready(client, tools);
                hub.save_cached_tools(&server);
                hub.report();
                return;
            }
            Err(e) => reason = e,
        }
    }
    if let Some(hub) = hub.upgrade().filter(|h| current(h)) {
        *server.state.lock().unwrap() = McpState::Failed(reason);
        hub.report();
    }
}

/// 建连接时先带上的令牌：手填了 Authorization 就完全不碰 OAuth；否则用存着的那份。
fn initial_auth(config: &ServerConfig) -> Option<Arc<crate::mcp_oauth::Auth>> {
    let manual = config.headers.keys().any(|k| k.eq_ignore_ascii_case("authorization"));
    if manual {
        return None;
    }
    crate::mcp_oauth::load(&config.url).map(crate::mcp_oauth::Auth::new)
}

/// 走一遍授权：发现 → 注册 → 等浏览器回调 → 换 token。期间把授权地址报给界面（「登录」按钮）。
fn authorize(
    config: &ServerConfig,
    challenge: &str,
    on_auth: &mut dyn FnMut(&str),
) -> Result<Arc<crate::mcp_oauth::Auth>, String> {
    let pending = crate::mcp_oauth::prepare(&config.url, challenge, &config.oauth)
        .map_err(|e| format!("这个服务器要求 OAuth 授权，但{e}"))?;
    on_auth(&pending.url);
    let token = pending.wait()?;
    Ok(crate::mcp_oauth::Auth::new(token))
}

/// 连一次：起进程 / 建连接 → 握手 → 列工具；远程服务要授权时先走一遍 OAuth 再重来。
fn establish(
    hub: &Weak<McpHub>,
    server: &Arc<Server>,
    generation: u64,
) -> Result<(Arc<Client>, Vec<McpTool>), String> {
    let cwd = hub.upgrade().ok_or("内核已关闭")?.cwd.clone();
    // 断了：连上过的转去重连；还在握手时断的由握手那边报错
    let on_exit: Arc<dyn Fn(String) + Send + Sync> = {
        let (hub, server) = (hub.clone(), Arc::downgrade(server));
        Arc::new(move |reason: String| {
            let (Some(h), Some(server)) = (hub.upgrade(), server.upgrade()) else { return };
            if h.generation.load(Ordering::SeqCst) != generation
                || *server.state.lock().unwrap() != McpState::Ready
            {
                return;
            }
            server.tools.lock().unwrap().clear();
            server.client.lock().unwrap().take();
            let who = server.config.name.clone();
            let (hub, server) = (hub.clone(), server.clone());
            let _ = std::thread::Builder::new()
                .name(format!("mcp-reconnect-{who}"))
                .spawn(move || reconnect(hub, server, generation, reason));
        })
    };
    let on_tools_changed: Arc<dyn Fn() + Send + Sync> = {
        let (hub, server) = (hub.clone(), Arc::downgrade(server));
        Arc::new(move || {
            let (hub, server) = (hub.clone(), server.clone());
            let _ = std::thread::Builder::new().name("mcp-relist".into()).spawn(move || {
                let (Some(hub), Some(server)) = (hub.upgrade(), server.upgrade()) else {
                    return;
                };
                let client = server.client.lock().unwrap().clone();
                if let Some(client) = client
                    && let Ok(tools) = list_tools(&client)
                    && hub.generation.load(Ordering::SeqCst) == generation
                {
                    server.replace_tools(tools);
                    hub.save_cached_tools(&server);
                    hub.report();
                }
            });
        })
    };
    let mut on_auth = {
        let (hub, server) = (hub.clone(), server.clone());
        move |url: &str| {
            let Some(hub) = hub.upgrade() else { return };
            if hub.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            *server.state.lock().unwrap() = McpState::NeedsAuth { url: url.to_string() };
            hub.report();
        }
    };
    let challenge = Arc::new(Mutex::new(None));
    let mut auth = initial_auth(&server.config);
    // 这一轮刚登录过：再回 401 就别再要登录了（服务器不认它自己发的令牌，登多少次都一样）
    let mut signed_in = false;
    let client = loop {
        // 只看这一次握手的 401，上一轮留下的挑战不算
        *challenge.lock().unwrap() = None;
        let client = Client::open(
            &server.config,
            &cwd,
            on_exit.clone(),
            on_tools_changed.clone(),
            auth.clone(),
            challenge.clone(),
        )?;
        let init = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "claudesktop", "version": env!("CARGO_PKG_VERSION") },
        });
        let init = client
            .request("initialize", init, INIT_TIMEOUT, &|| false)
            .map_err(|e| client.with_stderr(format!("握手失败：{e}")));
        match init {
            Ok(_) => break client,
            // 握手时回 401：带 Bearer 挑战就走 OAuth，授权完重连一次
            Err(reason) => {
                let Some(challenge) = challenge.lock().unwrap().clone() else {
                    return Err(reason);
                };
                if !challenge.to_ascii_lowercase().contains("bearer") {
                    return Err(reason);
                }
                if signed_in {
                    return Err(format!("登录完成了，但服务器还是拒绝访问：{reason}"));
                }
                if let Some(stale) = auth.take() {
                    drop(stale);
                    crate::mcp_oauth::forget(&server.config.url);
                }
                auth = Some(authorize(&server.config, &challenge, &mut on_auth)?);
                signed_in = true;
            }
        }
    };
    // 拿到令牌、握手过了：状态回到「连接中」，别把「登录」按钮留着
    if *server.state.lock().unwrap() != McpState::Connecting
        && let Some(hub) = hub.upgrade()
        && hub.generation.load(Ordering::SeqCst) == generation
    {
        *server.state.lock().unwrap() = McpState::Connecting;
        hub.report();
    }
    client.notify("notifications/initialized", json!({}));
    let tools = list_tools(&client).map_err(|e| client.with_stderr(format!("列工具失败：{e}")))?;
    Ok((client, tools))
}

impl Server {
    fn replace_tools(&self, tools: Vec<McpTool>) {
        *self.tools.lock().unwrap() =
            tools.into_iter().map(|tool| RegisteredTool::new(&self.config.name, tool)).collect();
    }

    /// 连上了：换上新连接和工具。
    fn ready(&self, client: Arc<Client>, tools: Vec<McpTool>) {
        self.replace_tools(tools);
        *self.client.lock().unwrap() = Some(client);
        *self.last_used.lock().unwrap() = Instant::now();
        *self.state.lock().unwrap() = McpState::Ready;
    }
}

const MAX_TOOL_LIST_PAGES: usize = 64;

/// `tools/list`（按 `nextCursor` 翻页）。
fn list_tools(client: &Client) -> Result<Vec<McpTool>, String> {
    list_tools_with(|cursor| {
        let params = match cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        client.request("tools/list", params, LIST_TIMEOUT, &|| false)
    })
}

fn list_tools_with(
    mut fetch_page: impl FnMut(Option<&str>) -> Result<Value, String>,
) -> Result<Vec<McpTool>, String> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen_cursors = std::collections::HashSet::new();
    let mut pages = 0usize;
    loop {
        pages += 1;
        let page = fetch_page(cursor.as_deref())?;
        for t in page.get("tools").and_then(Value::as_array).into_iter().flatten() {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            tools.push(McpTool {
                name: name.to_string(),
                description: t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                input_schema: t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
                read_only: t
                    .pointer("/annotations/readOnlyHint")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        }
        let next =
            page.get("nextCursor").and_then(Value::as_str).map(str::trim).filter(|c| !c.is_empty());
        let Some(next) = next else {
            return Ok(tools);
        };
        if !seen_cursors.insert(next.to_owned()) {
            return Err(format!("tools/list 返回了重复分页游标：{next}"));
        }
        if pages >= MAX_TOOL_LIST_PAGES {
            return Err(format!("tools/list 分页超过上限（{MAX_TOOL_LIST_PAGES} 页）"));
        }
        cursor = Some(next.to_owned());
    }
}

/// `tools/call` 的结果 → 工具输出：文本拼起来，图片进 `images`（有张数和大小上限，
/// 超出的写一行占位），音频 / 资源写一行占位；`isError` 算失败。
fn render_result(result: &Value) -> ToolOutput {
    let mut parts = Vec::new();
    let mut images = Vec::new();
    for item in result.get("content").and_then(Value::as_array).into_iter().flatten() {
        let field = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or_default();
        match field("type") {
            "text" => parts.push(field("text").to_string()),
            "image" => {
                let media_type = field("mimeType");
                let data = field("data");
                if data.is_empty() {
                    parts.push("[image missing data]".into());
                } else if images.len() >= IMAGES_MAX {
                    parts.push(format!("[image {media_type} dropped: too many images]"));
                } else if data.len() > IMAGE_MAX_B64 {
                    parts.push(format!(
                        "[image {media_type} dropped: {} KB is too large]",
                        data.len() / 1024 / 4 * 3
                    ));
                } else {
                    images.push(OutputImage {
                        media_type: if media_type.is_empty() {
                            "image/png".into()
                        } else {
                            media_type.into()
                        },
                        data: data.into(),
                    });
                }
            }
            "audio" => parts.push(format!("[audio {}]", field("mimeType"))),
            "resource" => {
                let r = item.get("resource");
                let text = r.and_then(|r| r.get("text")).and_then(Value::as_str);
                let uri = r.and_then(|r| r.get("uri")).and_then(Value::as_str).unwrap_or_default();
                parts.push(text.map_or_else(|| format!("[resource {uri}]"), String::from));
            }
            "resource_link" => parts.push(format!("[resource {}]", field("uri"))),
            _ => {}
        }
    }
    // 只给了结构化结果
    if parts.is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        parts.push(structured.to_string());
    }
    let mut content = parts.join("\n");
    if content.chars().count() > OUTPUT_MAX_CHARS {
        content =
            content.chars().take(OUTPUT_MAX_CHARS).collect::<String>() + "\n[output truncated]";
    }
    let summary = content
        .lines()
        .find(|l| !l.trim().is_empty())
        .map_or_else(|| "完成".into(), |l| short(l.trim(), 60));
    let output = if result.get("isError").and_then(Value::as_bool).unwrap_or(false) {
        ToolOutput::fail(content, format!("出错：{summary}"))
    } else {
        ToolOutput::ok(content, summary)
    };
    // 出错的结果也可能带图片（比如截图失败的现场），照样带上
    ToolOutput { images, ..output }
}

/// 截到 `n` 个字符，超出加省略号。
fn short(text: &str, n: usize) -> String {
    if text.chars().count() > n {
        text.chars().take(n).collect::<String>() + "…"
    } else {
        text.to_string()
    }
}

type Reply = Result<Value, String>;
/// 断线时的回调（只调一次）
type OnExit = Box<dyn FnOnce(String) + Send>;

/// 和服务器之间怎么收发。
enum Pipe {
    Stdio {
        stdin: Mutex<ChildStdin>,
        child: Mutex<Child>,
    },
    /// 建好 `Client` 之后才连（旧版 SSE 的读线程要拿着它的弱引用）
    Http(OnceLock<Http>),
}

/// 一个服务器上的 JSON-RPC 连接。释放时结束子进程（连同子孙）/ 结束远程会话。
struct Client {
    pipe: Pipe,
    /// 自己的弱引用：远程发消息的线程要拿着连接
    me: Weak<Client>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Reply>>>,
    next_id: AtomicU64,
    alive: AtomicBool,
    /// stderr 的开头和结尾几行（失败时附在原因后面；远程服务没有）
    stderr: Mutex<StderrLog>,
    on_tools_changed: Box<dyn Fn() + Send + Sync>,
    /// 断线时调一次
    on_exit: Mutex<Option<OnExit>>,
}

impl Client {
    fn open(
        config: &ServerConfig,
        cwd: &Path,
        on_exit: Arc<dyn Fn(String) + Send + Sync>,
        on_tools_changed: Arc<dyn Fn() + Send + Sync>,
        auth: Option<Arc<crate::mcp_oauth::Auth>>,
        challenge: Arc<Mutex<Option<String>>>,
    ) -> Result<Arc<Self>, String> {
        let new = |pipe: Pipe| {
            Arc::new_cyclic(|me| Self {
                pipe,
                me: me.clone(),
                pending: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
                alive: AtomicBool::new(true),
                stderr: Mutex::new(StderrLog::default()),
                on_tools_changed: Box::new(move || on_tools_changed()),
                on_exit: Mutex::new(Some(Box::new(move |reason| on_exit(reason)))),
            })
        };
        let kind = match config.transport {
            Transport::Stdio => None,
            Transport::Http => Some(mcp_http::Kind::Streamable),
            Transport::Sse => Some(mcp_http::Kind::Legacy),
        };
        if let Some(kind) = kind {
            let client = new(Pipe::Http(OnceLock::new()));
            let sink: Weak<dyn Sink> = client.me.clone();
            let http = Http::open(kind, &config.url, config.headers.clone(), auth, sink, challenge)
                .map_err(|e| match e {
                    mcp_http::OpenError::NeedsAuth(_) => "服务器要求授权".to_string(),
                    mcp_http::OpenError::Failed(reason) => reason,
                })?;
            if let Pipe::Http(slot) = &client.pipe {
                let _ = slot.set(http);
            }
            return Ok(client);
        }
        let mut child = spawn_process(config, cwd)?;
        let stdin = child.stdin.take().ok_or("拿不到子进程的 stdin")?;
        let stdout = child.stdout.take().ok_or("拿不到子进程的 stdout")?;
        let stderr = child.stderr.take();
        let client = new(Pipe::Stdio { stdin: Mutex::new(stdin), child: Mutex::new(child) });
        if let Some(stderr) = stderr {
            let weak = Arc::downgrade(&client);
            let _ = std::thread::Builder::new().name("mcp-stderr".into()).spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let Some(client) = weak.upgrade() else { return };
                    client.stderr.lock().unwrap().push(line);
                }
            });
        }
        // 读线程只拿弱引用：Client 释放（结束子进程）后 stdout 关闭，线程自己退出
        let weak = Arc::downgrade(&client);
        let _ = std::thread::Builder::new().name("mcp-stdout".into()).spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Some(client) = weak.upgrade() else { return };
                if let Ok(msg) = serde_json::from_str(&line) {
                    client.dispatch(msg);
                }
            }
            if let Some(client) = weak.upgrade() {
                client.closed("服务器进程已退出".into());
            }
        });
        Ok(client)
    }

    /// 处理服务器发来的一条消息：响应交给等它的请求；服务器的请求（ping 等）就地应答；通知按需处理。
    fn dispatch(&self, msg: Value) {
        let method = msg.get("method").and_then(Value::as_str);
        match (msg.get("id"), method) {
            (Some(id), None) => {
                let Some(id) = id.as_u64() else { return };
                let reply = match msg.get("error") {
                    Some(e) => Err(e
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("未知错误")
                        .to_string()),
                    None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                };
                if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
                    let _ = tx.send(reply);
                }
            }
            (Some(id), Some(method)) => {
                let reply = if method == "ping" {
                    json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                } else {
                    // 没声明 roots / sampling 等能力，别的请求一律不支持
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "Method not found" } })
                };
                self.send(&reply);
            }
            (None, Some("notifications/tools/list_changed")) => (self.on_tools_changed)(),
            _ => {}
        }
    }

    /// 发一条消息；本地写不进 stdin 时返回 false（远程的失败经 [`Sink::fail`] 回来）。
    fn send(&self, msg: &Value) -> bool {
        match &self.pipe {
            Pipe::Stdio { stdin, .. } => {
                let mut line = msg.to_string();
                line.push('\n');
                let mut stdin = stdin.lock().unwrap();
                stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_ok()
            }
            Pipe::Http(http) => {
                let (Some(http), Some(me)) = (http.get(), self.me.upgrade()) else {
                    return false;
                };
                http.send(msg, me);
                true
            }
        }
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// 发一个请求并等响应。超时、被停下或进程退出时返回原因；被停下时顺带告诉服务器取消。
    fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Reply {
        if !self.alive.load(Ordering::SeqCst) {
            return Err("连接已断开".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if !self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            self.pending.lock().unwrap().remove(&id);
            return Err("写不进服务器的 stdin".into());
        }
        let deadline = Instant::now() + timeout;
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(reply) => return reply,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("连接已断开".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let gave_up = if stopped() {
                        Some("已取消")
                    } else if Instant::now() >= deadline {
                        Some("超时")
                    } else {
                        None
                    };
                    if let Some(reason) = gave_up {
                        self.pending.lock().unwrap().remove(&id);
                        self.notify(
                            "notifications/cancelled",
                            json!({ "requestId": id, "reason": reason }),
                        );
                        return Err(format!("{method} {reason}"));
                    }
                }
            }
        }
    }

    /// 原因后面附上 stderr 的开头和结尾几行。
    fn with_stderr(&self, reason: String) -> String {
        match self.stderr.lock().unwrap().render() {
            Some(log) => format!("{reason}\n{log}"),
            None => reason,
        }
    }
}

impl Sink for Client {
    fn message(&self, msg: Value) {
        self.dispatch(msg);
    }

    fn fail(&self, id: u64, reason: String) {
        if let Some(tx) = self.pending.lock().unwrap().remove(&id) {
            let _ = tx.send(Err(reason));
        }
    }

    /// 断了：等着的请求都报错，通知外面（只通知一次）。
    fn closed(&self, reason: String) {
        self.alive.store(false, Ordering::SeqCst);
        for (_, tx) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(Err(reason.clone()));
        }
        let on_exit = self.on_exit.lock().unwrap().take();
        if let Some(on_exit) = on_exit {
            on_exit(self.with_stderr(reason));
        }
    }
}

/// stderr 只留开头和结尾各 [`STDERR_LINES`] 行（空行不算），中间的数一下。
#[derive(Default)]
struct StderrLog {
    head: Vec<String>,
    tail: VecDeque<String>,
    dropped: usize,
}

impl StderrLog {
    fn push(&mut self, line: String) {
        if line.trim().is_empty() {
            return;
        }
        if self.head.len() < STDERR_LINES {
            self.head.push(line);
            return;
        }
        self.tail.push_back(line);
        if self.tail.len() > STDERR_LINES {
            self.tail.pop_front();
            self.dropped += 1;
        }
    }

    fn render(&self) -> Option<String> {
        if self.head.is_empty() {
            return None;
        }
        let mut lines = self.head.clone();
        if self.dropped > 0 {
            lines.push(format!("…（省略 {} 行）", self.dropped));
        }
        lines.extend(self.tail.iter().cloned());
        Some(lines.join("\n"))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // 远程的会话由 `Http` 的 Drop 结束
        if let Pipe::Stdio { child, .. } = &self.pipe {
            crate::tools::kill_tree(&mut child.lock().unwrap());
        }
    }
}

/// 起服务器进程。Windows 上 `npx` 这类是 `.cmd` 脚本，直接起找不到，就套一层 `cmd /C` 再试。
fn spawn_process(config: &ServerConfig, cwd: &Path) -> Result<Child, String> {
    let build = |program: &str, args: &[String]| {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .envs(&config.env)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd
    };
    match build(&config.command, &config.args).spawn() {
        Ok(child) => Ok(child),
        #[cfg(windows)]
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut args = vec!["/C".to_string(), config.command.clone()];
            args.extend(config.args.iter().cloned());
            build("cmd", &args).spawn().map_err(|e| spawn_error(&config.command, &e))
        }
        Err(e) => Err(spawn_error(&config.command, &e)),
    }
}

/// 起进程失败的原因：最常见的是命令没装 / 不在 PATH 里。
fn spawn_error(command: &str, e: &std::io::Error) -> String {
    match e.kind() {
        // 推荐列表里的服务大多靠这两个跑：直接说该装什么
        std::io::ErrorKind::NotFound if command == "npx" => {
            "找不到命令 `npx`：先安装 Node.js（nodejs.org），装好后重启本应用".into()
        }
        std::io::ErrorKind::NotFound if command == "uvx" => {
            "找不到命令 `uvx`：先安装 uv（docs.astral.sh/uv），装好后重启本应用".into()
        }
        std::io::ErrorKind::NotFound => {
            format!("找不到命令 `{command}`：确认它已经装好、在 PATH 里，或者写完整路径")
        }
        std::io::ErrorKind::PermissionDenied => format!("没有权限运行 `{command}`"),
        _ => format!("起不来 `{command}`：{e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_code_format() {
        let servers = parse_config(
            r#"{"mcpServers": {
                "fs": {"command": "npx", "args": ["-y", "server-fs", "C:/x"], "env": {"K": "V"}},
                "off": {"command": "x", "disabled": true},
                "web": {"type": "http", "url": "https://example.com/mcp", "headers": {"X": "1"}},
                "bare": {"url": "http://h/mcp"},
                "old": {"type": "sse", "url": "http://h/sse"},
                "nourl": {"type": "http"},
                "odd": {"type": "ws", "url": "ws://h"},
                "bad": {"args": []}
            }}"#,
        )
        .unwrap();
        let by = |n: &str| servers.iter().find(|s| s.name == n).unwrap();
        assert_eq!(by("fs").args, ["-y", "server-fs", "C:/x"]);
        assert_eq!(by("fs").env.get("K").map(String::as_str), Some("V"));
        assert!(by("fs").unsupported.is_none());
        assert!(by("off").disabled);
        assert_eq!(
            (by("web").transport, by("web").unsupported.as_deref()),
            (Transport::Http, None)
        );
        assert_eq!(by("web").headers.get("X").map(String::as_str), Some("1"));
        // 没写 type、有 url 的是 Streamable HTTP
        assert_eq!(by("bare").transport, Transport::Http);
        assert_eq!(by("old").transport, Transport::Sse);
        assert!(by("nourl").unsupported.as_deref().unwrap().contains("url"));
        assert!(by("odd").unsupported.as_deref().unwrap().contains("ws"));
        assert!(by("bad").unsupported.is_some());
        assert!(parse_config("{}").is_err());
        assert!(parse_config("not json").is_err());
        assert!(parse_config(CONFIG_TEMPLATE).is_ok());
    }

    #[test]
    fn edits_servers_in_place() {
        let dir = std::env::temp_dir().join(format!("cd-mcp-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mcp.json");
        // 文件还没有：新建
        add_server(&path, "b", serde_json::json!({"command": "x"})).unwrap();
        add_server(&path, "a", serde_json::json!({"type": "http", "url": "https://a"})).unwrap();
        assert!(add_server(&path, "a", serde_json::json!({})).is_err());
        let names: Vec<String> = load_config(&path).unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["b", "a"]);
        set_server_disabled(&path, "b", true).unwrap();
        assert!(load_config(&path).unwrap()[0].disabled);
        set_server_disabled(&path, "b", false).unwrap();
        assert!(!load_config(&path).unwrap()[0].disabled);
        remove_server(&path, "b").unwrap();
        assert_eq!(load_config(&path).unwrap().len(), 1);
        // 文件坏了：不动它
        std::fs::write(&path, "{ oops").unwrap();
        assert!(add_server(&path, "c", serde_json::json!({})).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ oops");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expands_environment_variables() {
        let env = |k: &str| (k == "TOKEN").then(|| "abc".to_string());
        assert_eq!(expand("Bearer ${TOKEN}", &env), "Bearer abc");
        assert_eq!(expand("${NOPE:-dflt}/${TOKEN:-x}", &env), "dflt/abc");
        assert_eq!(expand("${NOPE}-${unclosed", &env), "-${unclosed");
    }

    #[test]
    fn stderr_keeps_head_and_tail() {
        let mut log = StderrLog::default();
        assert_eq!(log.render(), None);
        for i in 0..12 {
            log.push(format!("l{i}"));
            log.push(String::new());
        }
        assert_eq!(log.render().unwrap(), "l0\nl1\nl2\nl3\n…（省略 4 行）\nl8\nl9\nl10\nl11");
    }

    #[test]
    fn function_names_are_safe() {
        assert_eq!(function_name("github", "search_issues"), "mcp__github__search_issues");
        assert_eq!(function_name("my server", "a.b"), "mcp__my_server__a_b");
        assert_eq!(function_name(&"s".repeat(80), "t").len(), 64);
        assert!(is_mcp_tool("mcp__x__y") && !is_mcp_tool("read_file"));
    }

    #[test]
    fn cache_fingerprint_and_idle_reclaim_respect_activity() {
        let mut config =
            ServerConfig { name: "local".into(), command: "node".into(), ..Default::default() };
        let first = fingerprint(&config);
        config.cache_salt = "2.0".into();
        assert_ne!(first, fingerprint(&config));

        let server = Arc::new(Server {
            config,
            state: Mutex::new(McpState::Ready),
            tools: Mutex::new(Vec::new()),
            client: Mutex::new(None),
            last_used: Mutex::new(Instant::now() - IDLE_RECLAIM),
            active_calls: AtomicUsize::new(0),
        });
        let hub = McpHub::new(None, PathBuf::from("."), |_| {});
        hub.servers.lock().unwrap().push(server.clone());
        server.active_calls.fetch_add(1, Ordering::SeqCst);
        hub.reclaim_idle();
        assert_eq!(*server.state.lock().unwrap(), McpState::Ready);
        server.active_calls.fetch_sub(1, Ordering::SeqCst);
        hub.reclaim_idle();
        assert_eq!(*server.state.lock().unwrap(), McpState::Idle);
    }

    #[test]
    fn selected_specs_share_schemas_and_survive_list_replacement() {
        let schema = json!({"type":"object", "properties":{
            "payload":{"type":"string", "description":"schema content".repeat(4096)}
        }});
        let tool = |name: &str, read_only| McpTool {
            name: name.into(),
            description: format!("{name} description"),
            input_schema: schema.clone(),
            read_only,
        };
        let server = Arc::new(Server {
            config: ServerConfig { name: "local".into(), ..Default::default() },
            state: Mutex::new(McpState::Idle),
            tools: Mutex::new(Vec::new()),
            client: Mutex::new(None),
            last_used: Mutex::new(Instant::now()),
            active_calls: AtomicUsize::new(0),
        });
        server.replace_tools(vec![tool("read", true), tool("write", false)]);
        let hub = McpHub::new(None, PathBuf::from("."), |_| {});
        hub.servers.lock().unwrap().push(server.clone());
        let first = hub.specs(true, &[]);
        let again = hub.specs_for(true, &[], |name| name == "mcp__local__read");
        assert_eq!(again.len(), 1);
        assert!(std::ptr::eq(
            &first[0]["function"]["parameters"],
            &again[0]["function"]["parameters"]
        ));
        assert_eq!(hub.specs(false, &[]).len(), 1);
        assert!(hub.specs_for(true, &[], |_| false).is_empty());
        assert!(hub.specs(true, &["local".into()]).is_empty());
        assert_eq!(
            hub.descriptions(false, &[]),
            vec![("mcp__local__read".into(), "[MCP 服务器 local] read description".into())]
        );
        assert_eq!(hub.lookup("mcp__local__write"), Some(("local".into(), "write".into(), false)));
        assert_eq!(server.tools.lock().unwrap()[0].cached(), tool("read", true));
        let mut changed = tool("read", true);
        changed.input_schema = json!({"type":"object", "properties":{"new":{"type":"boolean"}}});
        server.replace_tools(vec![changed]);
        assert_eq!(first[0]["function"]["parameters"], schema);
        let current = hub.specs(true, &[]);
        assert_eq!(current[0]["function"]["parameters"]["properties"]["new"]["type"], "boolean");
        assert!(!std::ptr::eq(&*first[0], &*current[0]));
        assert!(hub.lookup("mcp__local__write").is_none());
        *server.state.lock().unwrap() = McpState::Failed("disconnected".into());
        assert!(hub.specs(true, &[]).is_empty());
        hub.stop();
        assert_eq!(first[0]["function"]["parameters"], schema);
    }

    #[test]
    fn renders_text_images_and_errors() {
        let ok = render_result(&json!({
            "content": [
                {"type": "text", "text": "第一行\n第二行"},
                {"type": "image", "mimeType": "image/png", "data": "QUJD"},
            ]
        }));
        assert!(ok.ok);
        assert_eq!(ok.content, "第一行\n第二行");
        assert_eq!(ok.summary, "第一行");
        // 图片进 `images`，带 mime；空 data / 缺 mime 的有兜底
        assert_eq!(
            ok.images,
            vec![OutputImage { media_type: "image/png".into(), data: "QUJD".into() }]
        );
        let no_mime = render_result(&json!({
            "content": [{"type": "image", "data": "QUJD"}]
        }));
        assert_eq!(no_mime.images[0].media_type, "image/png");
        let missing = render_result(&json!({
            "content": [{"type": "image", "mimeType": "image/png"}]
        }));
        assert!(missing.images.is_empty());
        assert!(missing.content.contains("[image missing data]"));
        // 张数超限：只留前 IMAGES_MAX 张，其余占位
        let many: Vec<_> = (0..6)
            .map(|i| json!({"type": "image", "mimeType": "image/png", "data": i.to_string()}))
            .collect();
        let many = render_result(&json!({ "content": many }));
        assert_eq!(many.images.len(), IMAGES_MAX);
        assert!(many.content.contains("dropped: too many images"));
        // 大小超限：整张丢掉留占位
        let huge = render_result(&json!({
            "content": [{"type": "image", "mimeType": "image/jpeg", "data": "x".repeat(IMAGE_MAX_B64 + 1)}]
        }));
        assert!(huge.images.is_empty());
        assert!(huge.content.contains("dropped"));
        let err = render_result(
            &json!({ "content": [{"type": "text", "text": "boom"}], "isError": true }),
        );
        assert!(!err.ok);
        assert_eq!(err.summary, "出错：boom");
        let structured = render_result(&json!({ "content": [], "structuredContent": {"n": 1} }));
        assert_eq!(structured.content, r#"{"n":1}"#);
    }

    #[test]
    fn list_tools_stops_on_empty_cursor() {
        let mut calls = 0;
        let tools = list_tools_with(|cursor| {
            calls += 1;
            assert!(cursor.is_none());
            Ok(json!({
                "tools": [{"name": "ping", "description": "pong"}],
                "nextCursor": "   "
            }))
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "ping");
    }

    #[test]
    fn list_tools_rejects_repeated_cursor() {
        let mut calls = 0;
        let err = list_tools_with(|_| {
            calls += 1;
            Ok(json!({
                "tools": [{"name": "ping"}],
                "nextCursor": "same-cursor"
            }))
        })
        .unwrap_err();
        assert_eq!(calls, 2);
        assert!(err.contains("重复分页游标"), "{err}");
    }

    #[test]
    fn list_tools_caps_max_pages() {
        let mut calls = 0usize;
        let err = list_tools_with(|_| {
            calls += 1;
            Ok(json!({
                "tools": [{"name": format!("t{calls}")}],
                "nextCursor": format!("c{calls}")
            }))
        })
        .unwrap_err();
        assert_eq!(calls, MAX_TOOL_LIST_PAGES);
        assert!(err.contains("分页超过上限"), "{err}");
    }
}
