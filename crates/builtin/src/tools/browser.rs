//! 内置浏览器（Browser Use）的工具定义、参数解析与 URL 校验。
//!
//! 只做纯数据定义和校验；实际浏览器执行通过 [`claudesktop_core::browser::BrowserDriver`]
//! 转发给桌面端的右侧 `BrowserPane`（WebView2）。

use crate::provider::ToolSpec;
use claudesktop_core::browser::{BrowserCommand, BrowserTarget};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::OnceLock;

pub const BROWSER_NAVIGATE: &str = "browser_navigate";
pub const BROWSER_SNAPSHOT: &str = "browser_snapshot";
pub const BROWSER_SCREENSHOT: &str = "browser_screenshot";
pub const BROWSER_CLICK: &str = "browser_click";
pub const BROWSER_TYPE: &str = "browser_type";
pub const BROWSER_PRESS_KEY: &str = "browser_press_key";
pub const BROWSER_SCROLL: &str = "browser_scroll";
pub const BROWSER_EVAL: &str = "browser_eval";

pub const BROWSER_FAMILY: &[&str] = &[
    BROWSER_NAVIGATE,
    BROWSER_SNAPSHOT,
    BROWSER_SCREENSHOT,
    BROWSER_CLICK,
    BROWSER_TYPE,
    BROWSER_PRESS_KEY,
    BROWSER_SCROLL,
    BROWSER_EVAL,
];

pub fn is_browser_tool(name: &str) -> bool {
    BROWSER_FAMILY.contains(&name)
}

fn spec_fn(name: &str, description: &str, parameters: Value) -> Value {
    json!({
        "type": "function",
        "function": { "name": name, "description": description, "parameters": parameters },
    })
}

fn navigate_spec() -> Value {
    spec_fn(
        BROWSER_NAVIGATE,
        "Open or control the built-in side browser pane inside claudesktop without stealing OS \
         window focus, and return a snapshot of the page. Omit `url` and `action` to inspect \
         the currently open page. Calling this automatically unlocks the sibling `browser_*` \
         interaction tools (`browser_snapshot`, `browser_screenshot`, `browser_click`, \
         `browser_type`, `browser_press_key`, `browser_scroll`, `browser_eval`). \
         The user sees an active control indicator and can take over at any time.",
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "URL to open (http/https or localhost). Omit to inspect the current open page."
                },
                "action": {
                    "type": "string",
                    "enum": ["back", "forward", "reload"],
                    "description": "Optional history/reload action instead of navigating to a new URL"
                }
            }
        }),
    )
}

fn snapshot_spec() -> Value {
    spec_fn(
        BROWSER_SNAPSHOT,
        "Read the current page in the built-in browser: returns URL, title, viewport/scroll \
         metrics, a numbered list of interactive elements `[e1]`, `[e2]`, ... with their roles \
         and labels, and visible text. Prefer this before clicking or typing.",
        json!({ "type": "object", "properties": {} }),
    )
}

fn screenshot_spec() -> Value {
    spec_fn(
        BROWSER_SCREENSHOT,
        "Capture a PNG screenshot of the current page in the built-in browser and attach it to \
         the conversation so you can inspect visual layout or images.",
        json!({
            "type": "object",
            "properties": {
                "full_page": {
                    "type": "boolean",
                    "description": "Capture beyond the visible viewport if supported (default: false)"
                }
            }
        }),
    )
}

fn click_spec() -> Value {
    spec_fn(
        BROWSER_CLICK,
        "Click an element in the built-in browser using a snapshot `ref` (e.g. `e3`), a CSS \
         `selector`, or viewport CSS pixel coordinates `x` and `y`.",
        json!({
            "type": "object",
            "properties": {
                "ref": { "type": "string", "description": "Element ref from browser_snapshot, e.g. e3" },
                "selector": { "type": "string", "description": "CSS selector" },
                "x": { "type": "number", "description": "Viewport X coordinate (CSS pixels)" },
                "y": { "type": "number", "description": "Viewport Y coordinate (CSS pixels)" }
            }
        }),
    )
}

fn type_spec() -> Value {
    spec_fn(
        BROWSER_TYPE,
        "Type text into the focused element or a target element (`ref` / `selector`) in the \
         built-in browser. Optionally clear existing text first or press Enter to submit.",
        json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "Text to type" },
                "ref": { "type": "string", "description": "Optional element ref from browser_snapshot" },
                "selector": { "type": "string", "description": "Optional CSS selector" },
                "clear": { "type": "boolean", "description": "Clear existing value before typing (default: false)" },
                "submit": { "type": "boolean", "description": "Press Enter after typing (default: false)" }
            },
            "required": ["text"]
        }),
    )
}

fn press_key_spec() -> Value {
    spec_fn(
        BROWSER_PRESS_KEY,
        "Send a single key press to the built-in browser (e.g. Enter, Escape, Tab, ArrowDown, \
         Backspace).",
        json!({
            "type": "object",
            "properties": {
                "key": { "type": "string", "description": "Key name, e.g. Enter, Escape, Tab, ArrowDown" }
            },
            "required": ["key"]
        }),
    )
}

fn scroll_spec() -> Value {
    spec_fn(
        BROWSER_SCROLL,
        "Scroll the page or a target element (`ref` / `selector`) in the built-in browser.",
        json!({
            "type": "object",
            "properties": {
                "direction": {
                    "type": "string",
                    "enum": ["down", "up", "left", "right"],
                    "description": "Scroll direction (default: down)"
                },
                "amount": {
                    "type": "number",
                    "description": "Scroll distance in CSS pixels (default: 500)"
                },
                "ref": { "type": "string", "description": "Optional scrollable element ref" },
                "selector": { "type": "string", "description": "Optional scrollable CSS selector" }
            }
        }),
    )
}

fn eval_spec() -> Value {
    spec_fn(
        BROWSER_EVAL,
        "Evaluate a JavaScript expression in the built-in browser page context (awaits \
         promises) and return its JSON-serialized value.",
        json!({
            "type": "object",
            "properties": {
                "script": { "type": "string", "description": "JavaScript expression or async IIFE to evaluate" }
            },
            "required": ["script"]
        }),
    )
}

/// Code 会话可用的内置浏览器工具：`writable = false`（Plan 模式）只给只读快照与截图。
pub fn browser_specs(writable: bool) -> Vec<ToolSpec> {
    static SPECS: [OnceLock<Vec<ToolSpec>>; 2] = [const { OnceLock::new() }; 2];
    SPECS[writable as usize]
        .get_or_init(|| {
            let values = if writable {
                vec![
                    navigate_spec(),
                    snapshot_spec(),
                    screenshot_spec(),
                    click_spec(),
                    type_spec(),
                    press_key_spec(),
                    scroll_spec(),
                    eval_spec(),
                ]
            } else {
                vec![snapshot_spec(), screenshot_spec()]
            };
            values.into_iter().map(ToolSpec::from).collect()
        })
        .clone()
}

/// 聊天会话（`web = true`）可用的内置浏览器工具：不给任意 JS 执行（`browser_eval`）。
pub fn chat_browser_specs() -> Vec<ToolSpec> {
    static CHAT_SPECS: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    CHAT_SPECS
        .get_or_init(|| {
            vec![
                navigate_spec(),
                snapshot_spec(),
                screenshot_spec(),
                click_spec(),
                type_spec(),
                press_key_spec(),
                scroll_spec(),
            ]
            .into_iter()
            .map(ToolSpec::from)
            .collect()
        })
        .clone()
}

/// 校验并规范化内置浏览器地址：
/// - 拦截 `file:`、`javascript:`、`data:` 及非 `http`/`https`/`about:blank` 协议
/// - 本机地址（`localhost` / `127.0.0.1` / `[::1]`）补 `http://`，其余域名补 `https://`
pub fn normalize_browser_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("browser_navigate: `url` is empty".into());
    }
    if trimmed.contains(char::is_whitespace) {
        return Err(format!("browser_navigate: invalid URL `{trimmed}` (contains whitespace)"));
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".into());
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let lower = scheme.to_ascii_lowercase();
        if lower != "http" && lower != "https" {
            return Err(format!(
                "browser_navigate: scheme `{scheme}` is not allowed (only http, https, or about:blank)"
            ));
        }
        if rest.is_empty() {
            return Err("browser_navigate: URL host is missing".into());
        }
        return Ok(trimmed.to_string());
    }
    if let Some((scheme, _)) = trimmed.split_once(':') {
        // 形如 `javascript:alert(1)`、`data:text/html,...`、`file:/...` 都拦掉；
        // 但 `localhost:3000` / `example.com:8080` 的冒号后面是端口，不能误杀。
        let after = &trimmed[scheme.len() + 1..];
        let looks_like_port = !after.is_empty()
            && after.split('/').next().unwrap_or_default().chars().all(|c| c.is_ascii_digit());
        if !looks_like_port && !trimmed.starts_with('[') {
            return Err(format!(
                "browser_navigate: scheme `{scheme}` is not allowed (only http, https, or about:blank)"
            ));
        }
    }
    let scheme = if is_local_host(trimmed) { "http" } else { "https" };
    Ok(format!("{scheme}://{trimmed}"))
}

fn is_local_host(typed: &str) -> bool {
    let authority = typed.split('/').next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn target_from(
    r#ref: Option<String>,
    selector: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
) -> Result<Option<BrowserTarget>, String> {
    if let Some(r) = r#ref.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        return Ok(Some(BrowserTarget::Ref(r)));
    }
    if let Some(sel) = selector.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        return Ok(Some(BrowserTarget::Selector(sel)));
    }
    match (x, y) {
        (Some(x), Some(y)) => {
            if !x.is_finite() || !y.is_finite() {
                return Err("Coordinates `x` and `y` must be finite numbers".into());
            }
            Ok(Some(BrowserTarget::Point { x, y }))
        }
        (Some(_), None) | (None, Some(_)) => {
            Err("Both `x` and `y` are required when clicking by coordinates".into())
        }
        (None, None) => Ok(None),
    }
}

/// 工具名 + JSON 参数 → [`BrowserCommand`]。
pub fn parse_browser_action(name: &str, arguments: &str) -> Result<BrowserCommand, String> {
    let args = if arguments.trim().is_empty() { "{}" } else { arguments };
    fn de<T: for<'a> Deserialize<'a>>(name: &str, args: &str) -> Result<T, String> {
        serde_json::from_str(args).map_err(|e| format!("Invalid arguments for {name}: {e}"))
    }

    match name {
        BROWSER_NAVIGATE => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default)]
                url: Option<String>,
                #[serde(default)]
                action: Option<String>,
            }
            let a: Args = de(name, args)?;
            if let Some(action) = a.action.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return match action {
                    "back" => Ok(BrowserCommand::Back),
                    "forward" => Ok(BrowserCommand::Forward),
                    "reload" => Ok(BrowserCommand::Reload),
                    other => Err(format!(
                        "{BROWSER_NAVIGATE}: unknown action `{other}` (expected back, forward, or reload)"
                    )),
                };
            }
            let url = match a.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(raw) => Some(normalize_browser_url(raw)?),
                None => None,
            };
            Ok(BrowserCommand::Navigate { url })
        }
        BROWSER_SNAPSHOT => {
            let _: serde_json::Value = de(name, args)?;
            Ok(BrowserCommand::Snapshot)
        }
        BROWSER_SCREENSHOT => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default)]
                full_page: bool,
            }
            let a: Args = de(name, args)?;
            Ok(BrowserCommand::Screenshot { full_page: a.full_page })
        }
        BROWSER_CLICK => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(rename = "ref", default)]
                element_ref: Option<String>,
                #[serde(default)]
                selector: Option<String>,
                #[serde(default)]
                x: Option<f64>,
                #[serde(default)]
                y: Option<f64>,
            }
            let a: Args = de(name, args)?;
            let target = target_from(a.element_ref, a.selector, a.x, a.y)?.ok_or_else(|| {
                format!("{BROWSER_CLICK}: provide `ref`, `selector`, or both `x` and `y`")
            })?;
            Ok(BrowserCommand::Click { target })
        }
        BROWSER_TYPE => {
            #[derive(Deserialize)]
            struct Args {
                text: String,
                #[serde(rename = "ref", default)]
                element_ref: Option<String>,
                #[serde(default)]
                selector: Option<String>,
                #[serde(default)]
                clear: bool,
                #[serde(default)]
                submit: bool,
            }
            let a: Args = de(name, args)?;
            let target = target_from(a.element_ref, a.selector, None, None)?;
            Ok(BrowserCommand::Type { target, text: a.text, clear: a.clear, submit: a.submit })
        }
        BROWSER_PRESS_KEY => {
            #[derive(Deserialize)]
            struct Args {
                key: String,
            }
            let a: Args = de(name, args)?;
            let key = a.key.trim().to_string();
            if key.is_empty() {
                return Err(format!("{BROWSER_PRESS_KEY}: `key` is required"));
            }
            Ok(BrowserCommand::PressKey { key })
        }
        BROWSER_SCROLL => {
            #[derive(Deserialize)]
            struct Args {
                #[serde(default)]
                direction: Option<String>,
                #[serde(default)]
                amount: Option<f64>,
                #[serde(rename = "ref", default)]
                element_ref: Option<String>,
                #[serde(default)]
                selector: Option<String>,
            }
            let a: Args = de(name, args)?;
            let amount = a.amount.unwrap_or(500.0);
            if !amount.is_finite() || amount < 0.0 {
                return Err(format!("{BROWSER_SCROLL}: `amount` must be a non-negative number"));
            }
            let direction = a.direction.as_deref().unwrap_or("down").trim();
            let (delta_x, delta_y) = match direction {
                "down" => (0.0, amount),
                "up" => (0.0, -amount),
                "right" => (amount, 0.0),
                "left" => (-amount, 0.0),
                other => {
                    return Err(format!(
                        "{BROWSER_SCROLL}: invalid direction `{other}` (expected down, up, left, or right)"
                    ));
                }
            };
            let target = target_from(a.element_ref, a.selector, None, None)?;
            Ok(BrowserCommand::Scroll { delta_x, delta_y, target })
        }
        BROWSER_EVAL => {
            #[derive(Deserialize)]
            struct Args {
                script: String,
            }
            let a: Args = de(name, args)?;
            if a.script.trim().is_empty() {
                return Err(format!("{BROWSER_EVAL}: `script` is empty"));
            }
            Ok(BrowserCommand::Eval { script: a.script })
        }
        other => Err(format!("Unknown browser tool `{other}`")),
    }
}

/// 给 UI 工具行和气泡状态使用的中文动作标题。
pub fn browser_action_title(cmd: &BrowserCommand) -> String {
    match cmd {
        BrowserCommand::Navigate { url: Some(url) } => {
            format!("浏览器 打开 {}", clip_text(url, 48))
        }
        BrowserCommand::Navigate { url: None } => "浏览器 查看当前页".into(),
        BrowserCommand::Snapshot => "浏览器 读取页面结构".into(),
        BrowserCommand::Screenshot { full_page: true } => "浏览器 截取整页".into(),
        BrowserCommand::Screenshot { full_page: false } => "浏览器 截图".into(),
        BrowserCommand::Click { target } => format!("浏览器 点击 {}", target_label(target)),
        BrowserCommand::Type { text, .. } => format!("浏览器 输入「{}」", clip_text(text, 20)),
        BrowserCommand::PressKey { key } => format!("浏览器 按键 {key}"),
        BrowserCommand::Scroll { delta_x, delta_y, .. } => {
            if delta_y.abs() >= delta_x.abs() {
                if *delta_y < 0.0 {
                    "浏览器 向上滚动".into()
                } else {
                    "浏览器 向下滚动".into()
                }
            } else if *delta_x < 0.0 {
                "浏览器 向左滚动".into()
            } else {
                "浏览器 向右滚动".into()
            }
        }
        BrowserCommand::Eval { .. } => "浏览器 执行脚本".into(),
        BrowserCommand::Back => "浏览器 后退".into(),
        BrowserCommand::Forward => "浏览器 前进".into(),
        BrowserCommand::Reload => "浏览器 刷新".into(),
    }
}

fn target_label(target: &BrowserTarget) -> String {
    match target {
        BrowserTarget::Ref(r) => r.clone(),
        BrowserTarget::Selector(s) => clip_text(s, 24),
        BrowserTarget::Point { x, y } => format!("({:.0}, {:.0})", x, y),
    }
}

fn clip_text(text: &str, max_chars: usize) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match clean.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", &clean[..cut]),
        None => clean,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_blocks_dangerous_schemes_and_normalizes_hosts() {
        assert_eq!(normalize_browser_url("example.com/a").unwrap(), "https://example.com/a");
        assert_eq!(
            normalize_browser_url("localhost:3000/app").unwrap(),
            "http://localhost:3000/app"
        );
        assert_eq!(normalize_browser_url("127.0.0.1:8080").unwrap(), "http://127.0.0.1:8080");
        assert_eq!(normalize_browser_url("[::1]:5173").unwrap(), "http://[::1]:5173");
        assert_eq!(normalize_browser_url("https://docs.rs").unwrap(), "https://docs.rs");
        assert_eq!(normalize_browser_url("about:blank").unwrap(), "about:blank");

        assert!(normalize_browser_url("file:///C:/Windows/win.ini").is_err());
        assert!(normalize_browser_url("javascript:alert(1)").is_err());
        assert!(normalize_browser_url("data:text/html,hi").is_err());
        assert!(normalize_browser_url("chrome://settings").is_err());
        assert!(normalize_browser_url("   ").is_err());
        assert!(normalize_browser_url("not a url").is_err());
    }

    #[test]
    fn parse_all_browser_tools() {
        assert_eq!(
            parse_browser_action(BROWSER_NAVIGATE, "{}").unwrap(),
            BrowserCommand::Navigate { url: None }
        );
        assert_eq!(
            parse_browser_action(BROWSER_NAVIGATE, r#"{"url":"localhost:5173"}"#).unwrap(),
            BrowserCommand::Navigate { url: Some("http://localhost:5173".into()) }
        );
        assert_eq!(
            parse_browser_action(BROWSER_NAVIGATE, r#"{"action":"back"}"#).unwrap(),
            BrowserCommand::Back
        );
        assert_eq!(parse_browser_action(BROWSER_SNAPSHOT, "{}").unwrap(), BrowserCommand::Snapshot);
        assert_eq!(
            parse_browser_action(BROWSER_SCREENSHOT, r#"{"full_page":true}"#).unwrap(),
            BrowserCommand::Screenshot { full_page: true }
        );
        assert_eq!(
            parse_browser_action(BROWSER_CLICK, r#"{"ref":"e3"}"#).unwrap(),
            BrowserCommand::Click { target: BrowserTarget::Ref("e3".into()) }
        );
        assert_eq!(
            parse_browser_action(BROWSER_CLICK, r#"{"x":120,"y":240}"#).unwrap(),
            BrowserCommand::Click { target: BrowserTarget::Point { x: 120.0, y: 240.0 } }
        );
        assert!(parse_browser_action(BROWSER_CLICK, "{}").is_err());
        assert!(parse_browser_action(BROWSER_CLICK, r#"{"x":10}"#).is_err());

        assert_eq!(
            parse_browser_action(
                BROWSER_TYPE,
                r#"{"ref":"e2","text":"hello","clear":true,"submit":true}"#
            )
            .unwrap(),
            BrowserCommand::Type {
                target: Some(BrowserTarget::Ref("e2".into())),
                text: "hello".into(),
                clear: true,
                submit: true,
            }
        );
        assert_eq!(
            parse_browser_action(BROWSER_PRESS_KEY, r#"{"key":"Enter"}"#).unwrap(),
            BrowserCommand::PressKey { key: "Enter".into() }
        );
        assert_eq!(
            parse_browser_action(BROWSER_SCROLL, r#"{"direction":"up","amount":300}"#).unwrap(),
            BrowserCommand::Scroll { delta_x: 0.0, delta_y: -300.0, target: None }
        );
        assert_eq!(
            parse_browser_action(BROWSER_EVAL, r#"{"script":"document.title"}"#).unwrap(),
            BrowserCommand::Eval { script: "document.title".into() }
        );
    }

    #[test]
    fn plan_and_chat_browser_specs_restrict_write_tools() {
        let names_of = |specs: Vec<ToolSpec>| -> Vec<String> {
            specs
                .iter()
                .filter_map(|s| s["function"]["name"].as_str().map(str::to_string))
                .collect()
        };
        let plan_names = names_of(browser_specs(false));
        assert_eq!(plan_names, vec![BROWSER_SNAPSHOT, BROWSER_SCREENSHOT]);

        let code_names = names_of(browser_specs(true));
        assert_eq!(code_names.len(), BROWSER_FAMILY.len());

        let chat_names = names_of(chat_browser_specs());
        assert!(!chat_names.iter().any(|n| n == BROWSER_EVAL));
        assert!(chat_names.iter().any(|n| n == BROWSER_NAVIGATE));
        assert!(chat_names.iter().any(|n| n == BROWSER_CLICK));
    }
}
