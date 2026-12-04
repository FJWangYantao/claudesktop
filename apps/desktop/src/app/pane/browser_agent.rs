//! 内置浏览器的页面注入层（Shadow DOM 控权光效与气泡）、DOM 快照与 CDP 操控原语。
//!
//! 所有直接操作 `wry::WebView` / WebView2 COM 的函数必须在主（UI）线程上调用；
//! 这里把异步脚本和 CDP 调用包装成 `futures::channel::oneshot::Receiver`，由 `BrowserPane`
//! 在 `cx.spawn_in` 协程里串行等待并检查是否已被用户接管。

use claudesktop_core::PromptImage;
use claudesktop_core::browser::{BrowserControlState, BrowserResponse, BrowserTarget};
use futures::channel::oneshot;
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use wry::WebView;

/// 初始化脚本：向页面挂载独立 Shadow DOM 覆盖层（边缘蓝光、点击拦截罩、顶部「Agent 控制中」气泡、
/// 底部「接管」/「交还 Agent / 停止」气泡，以及点击波纹）。
pub(crate) const OVERLAY_INIT_JS: &str = r#"(() => {
  if (window.__claudesktopOverlay) return;
  const HOST_ID = "__claudesktop_browser_overlay__";
  let mode = window.__cdOverlayMode || "idle";
  let shield = window.__cdOverlayShield !== false;
  let hidden = false;
  let root = null;
  let host = null;

  const CSS = `
    :host {
      position: fixed;
      inset: 0;
      z-index: 2147483647;
      pointer-events: none;
      display: block;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
    }
    .wrap {
      position: fixed;
      inset: 0;
      pointer-events: none;
      display: none;
    }
    .wrap[data-mode="controlling"],
    .wrap[data-mode="takeover"] {
      display: block;
    }
    .glow {
      position: fixed;
      inset: 0;
      pointer-events: none;
      box-sizing: border-box;
      border: 2px solid rgba(23, 131, 255, 0.9);
      box-shadow:
        inset 0 0 0 1px rgba(125, 195, 255, 0.45),
        inset 0 0 20px rgba(23, 131, 255, 0.52),
        inset 0 0 46px rgba(59, 155, 255, 0.28);
      animation: cdGlowPulse 2.4s ease-in-out infinite;
      display: none;
    }
    .wrap[data-mode="controlling"] .glow {
      display: block;
    }
    .shield {
      position: fixed;
      inset: 0;
      pointer-events: auto;
      background: transparent;
      cursor: default;
      display: none;
    }
    .wrap[data-mode="controlling"][data-shield="1"] .shield {
      display: block;
    }
    .top-pill {
      position: fixed;
      top: 14px;
      left: 50%;
      transform: translateX(-50%);
      pointer-events: none;
      display: inline-flex;
      align-items: center;
      gap: 8px;
      padding: 6px 14px;
      border-radius: 999px;
      background: rgba(15, 22, 34, 0.84);
      backdrop-filter: blur(12px);
      -webkit-backdrop-filter: blur(12px);
      color: #F4F7FB;
      font-size: 12px;
      font-weight: 500;
      letter-spacing: 0.01em;
      border: 1px solid rgba(59, 155, 255, 0.48);
      box-shadow: 0 6px 20px rgba(0, 0, 0, 0.28), 0 0 16px rgba(23, 131, 255, 0.28);
      white-space: nowrap;
      user-select: none;
    }
    .wrap[data-mode="takeover"] .top-pill {
      background: rgba(24, 24, 28, 0.82);
      border-color: rgba(255, 255, 255, 0.16);
      box-shadow: 0 6px 20px rgba(0, 0, 0, 0.26);
    }
    .dot {
      width: 7px;
      height: 7px;
      border-radius: 50%;
      background: #3B9BFF;
      box-shadow: 0 0 8px rgba(59, 155, 255, 0.9);
      animation: cdDotPulse 1.5s ease-in-out infinite;
    }
    .wrap[data-mode="takeover"] .dot {
      background: #A0AAB8;
      box-shadow: none;
      animation: none;
    }
    .bottom-dock {
      position: fixed;
      bottom: 18px;
      left: 50%;
      transform: translateX(-50%);
      pointer-events: auto;
      display: inline-flex;
      align-items: center;
      gap: 6px;
      user-select: none;
    }
    .btn {
      appearance: none;
      border: 1px solid rgba(59, 155, 255, 0.55);
      background: rgba(15, 22, 34, 0.88);
      backdrop-filter: blur(12px);
      -webkit-backdrop-filter: blur(12px);
      color: #FFFFFF;
      font-size: 12px;
      font-weight: 600;
      line-height: 1;
      padding: 8px 16px;
      border-radius: 999px;
      cursor: pointer;
      display: inline-flex;
      align-items: center;
      gap: 6px;
      box-shadow: 0 8px 24px rgba(0, 0, 0, 0.34), 0 0 18px rgba(23, 131, 255, 0.28);
      transition: background 140ms ease, border-color 140ms ease, transform 120ms ease;
    }
    .btn:hover {
      background: #1783FF;
      border-color: #7DC3FF;
    }
    .btn:active {
      transform: scale(0.97);
    }
    .btn-primary {
      background: #0F6FE0;
      border-color: #5EB0FF;
    }
    .btn-primary:hover {
      background: #1783FF;
    }
    .btn-ghost {
      background: rgba(24, 24, 28, 0.84);
      border-color: rgba(255, 255, 255, 0.2);
      color: #E2E6ED;
      font-weight: 500;
      padding: 8px 13px;
      box-shadow: 0 8px 22px rgba(0, 0, 0, 0.28);
    }
    .btn-ghost:hover {
      background: rgba(54, 56, 64, 0.94);
      border-color: rgba(255, 255, 255, 0.34);
      color: #FFFFFF;
    }
    .ripple {
      position: fixed;
      width: 24px;
      height: 24px;
      margin-left: -12px;
      margin-top: -12px;
      border-radius: 50%;
      border: 2px solid #3B9BFF;
      background: rgba(23, 131, 255, 0.22);
      pointer-events: none;
      animation: cdClickRipple 420ms ease-out forwards;
    }
    @keyframes cdGlowPulse {
      0%, 100% {
        box-shadow:
          inset 0 0 0 1px rgba(125, 195, 255, 0.4),
          inset 0 0 16px rgba(23, 131, 255, 0.45),
          inset 0 0 40px rgba(59, 155, 255, 0.24);
      }
      50% {
        box-shadow:
          inset 0 0 0 1px rgba(125, 195, 255, 0.65),
          inset 0 0 26px rgba(23, 131, 255, 0.72),
          inset 0 0 58px rgba(59, 155, 255, 0.4);
      }
    }
    @keyframes cdDotPulse {
      0%, 100% { opacity: 1; transform: scale(1); }
      50% { opacity: 0.45; transform: scale(0.82); }
    }
    @keyframes cdClickRipple {
      0% { opacity: 0.95; transform: scale(0.45); }
      100% { opacity: 0; transform: scale(2.1); }
    }
    @media (prefers-reduced-motion: reduce) {
      .glow, .dot, .ripple { animation: none !important; }
    }
  `;

  function send(type) {
    try {
      if (window.ipc && typeof window.ipc.postMessage === "function") {
        window.ipc.postMessage(JSON.stringify({ type }));
      }
    } catch (_) {}
  }

  function ensureMounted() {
    const parent = document.documentElement;
    if (!parent) return null;
    if (host && host.isConnected && root) return root;
    let existing = document.getElementById(HOST_ID);
    if (existing && existing !== host) existing.remove();
    host = document.createElement("div");
    host.id = HOST_ID;
    host.setAttribute("data-claudesktop-overlay", "1");
    root = host.attachShadow({ mode: "closed" });
    const style = document.createElement("style");
    style.textContent = CSS;
    const wrap = document.createElement("div");
    wrap.className = "wrap";
    wrap.innerHTML = `
      <div class="glow"></div>
      <div class="shield"></div>
      <div class="top-pill"><span class="dot"></span><span class="top-label">Agent 控制中</span></div>
      <div class="bottom-dock"></div>
    `;
    root.appendChild(style);
    root.appendChild(wrap);
    parent.appendChild(host);
    renderState();
    return root;
  }

  function renderState() {
    if (!host || !root) return;
    host.style.display = hidden || mode === "idle" ? "none" : "block";
    const wrap = root.querySelector(".wrap");
    if (!wrap) return;
    wrap.setAttribute("data-mode", mode);
    wrap.setAttribute("data-shield", shield ? "1" : "0");
    const topLabel = root.querySelector(".top-label");
    const dock = root.querySelector(".bottom-dock");
    if (!topLabel || !dock) return;
    if (mode === "controlling") {
      topLabel.textContent = "Agent 控制中";
      if (!dock.querySelector('[data-action="takeover"]')) {
        dock.innerHTML = "";
        const btn = document.createElement("button");
        btn.className = "btn";
        btn.setAttribute("data-action", "takeover");
        btn.textContent = "接管";
        btn.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          send("takeover");
        });
        dock.appendChild(btn);
      }
    } else if (mode === "takeover") {
      topLabel.textContent = "已接管";
      if (!dock.querySelector('[data-action="handback"]')) {
        dock.innerHTML = "";
        const handback = document.createElement("button");
        handback.className = "btn btn-primary";
        handback.setAttribute("data-action", "handback");
        handback.textContent = "交还 Agent";
        handback.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          send("handback");
        });
        const stop = document.createElement("button");
        stop.className = "btn btn-ghost";
        stop.setAttribute("data-action", "stop");
        stop.textContent = "停止";
        stop.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          send("stop");
        });
        dock.appendChild(handback);
        dock.appendChild(stop);
      }
    } else {
      dock.innerHTML = "";
    }
  }

  window.__claudesktopOverlay = {
    setState(nextMode) {
      mode = nextMode || "idle";
      window.__cdOverlayMode = mode;
      ensureMounted();
      renderState();
    },
    setShield(on) {
      shield = !!on;
      window.__cdOverlayShield = shield;
      ensureMounted();
      renderState();
    },
    setHiddenForCapture(nextHidden) {
      hidden = !!nextHidden;
      if (host) host.style.display = hidden || mode === "idle" ? "none" : "block";
    },
    flashClick(x, y) {
      const sr = ensureMounted();
      if (!sr) return;
      const dot = document.createElement("div");
      dot.className = "ripple";
      dot.style.left = `${x}px`;
      dot.style.top = `${y}px`;
      sr.appendChild(dot);
      setTimeout(() => dot.remove(), 450);
    },
  };

  if (document.documentElement) {
    ensureMounted();
    const obs = new MutationObserver(() => {
      if (document.documentElement && !document.getElementById(HOST_ID)) {
        host = null;
        root = null;
        ensureMounted();
      }
    });
    obs.observe(document.documentElement, { childList: true });
  } else {
    document.addEventListener("DOMContentLoaded", ensureMounted, { once: true });
  }
})();"#;

/// 提取页面 DOM 快照：标记最多 150 个可见可交互元素（`data-cd-ref="e1"`..）并返回可见正文。
pub(crate) const SNAPSHOT_JS: &str = r##"(() => {
  const MAX_ELEMS = 150;
  const MAX_TEXT = 8000;
  const isVisible = (el) => {
    if (!el || el.id === "__claudesktop_browser_overlay__") return false;
    if (el.closest && el.closest("#__claudesktop_browser_overlay__")) return false;
    const style = window.getComputedStyle(el);
    if (!style || style.display === "none" || style.visibility === "hidden") return false;
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  };
  document.querySelectorAll("[data-cd-ref]").forEach((el) => el.removeAttribute("data-cd-ref"));
  const selector = 'a[href], button, input, textarea, select, [role="button"], [role="link"], [role="textbox"], [role="tab"], [role="menuitem"], [role="checkbox"], [role="radio"], [contenteditable="true"], [onclick]';
  const elements = [];
  let idx = 1;
  for (const el of document.querySelectorAll(selector)) {
    if (elements.length >= MAX_ELEMS) break;
    if (!isVisible(el)) continue;
    const rect = el.getBoundingClientRect();
    const ref = `e${idx++}`;
    el.setAttribute("data-cd-ref", ref);
    const tag = (el.tagName || "").toLowerCase();
    const role = el.getAttribute("role") || el.getAttribute("type") || "";
    const aria = el.getAttribute("aria-label") || "";
    const rawText = aria || el.innerText || el.textContent || "";
    const text = rawText.replace(/\s+/g, " ").trim().slice(0, 100);
    const placeholder = (el.getAttribute("placeholder") || "").slice(0, 60);
    const value = (tag === "input" || tag === "textarea" || tag === "select")
      ? (el.type === "password" ? "***" : String(el.value || "").slice(0, 60))
      : "";
    const href = tag === "a" ? (el.getAttribute("href") || "").slice(0, 120) : "";
    elements.push({
      ref,
      tag,
      role,
      text,
      placeholder,
      value,
      href,
      x: Math.round(rect.left + rect.width / 2),
      y: Math.round(rect.top + rect.height / 2),
    });
  }
  const clone = document.body ? document.body.cloneNode(true) : null;
  if (clone) {
    clone.querySelectorAll("#__claudesktop_browser_overlay__, script, style, noscript").forEach((n) => n.remove());
  }
  const rawBody = clone ? (clone.innerText || clone.textContent || "") : "";
  const bodyText = rawBody
    .split(/\n+/)
    .map((l) => l.trim())
    .filter(Boolean)
    .join("\n")
    .slice(0, MAX_TEXT);
  return {
    url: location.href || "",
    title: document.title || "",
    viewport: {
      width: window.innerWidth || 0,
      height: window.innerHeight || 0,
      scrollX: Math.round(window.scrollX || 0),
      scrollY: Math.round(window.scrollY || 0),
      scrollHeight: document.documentElement ? (document.documentElement.scrollHeight || 0) : 0,
    },
    elements,
    text: bodyText,
  };
})()"##;

#[derive(Deserialize)]
struct SnapshotPayload {
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    viewport: SnapshotViewport,
    #[serde(default)]
    elements: Vec<SnapshotElement>,
    #[serde(default)]
    text: String,
}

#[derive(Default, Deserialize)]
struct SnapshotViewport {
    #[serde(default)]
    width: i64,
    #[serde(default)]
    height: i64,
    #[serde(default, rename = "scrollX")]
    scroll_x: i64,
    #[serde(default, rename = "scrollY")]
    scroll_y: i64,
    #[serde(default, rename = "scrollHeight")]
    scroll_height: i64,
}

#[derive(Deserialize)]
struct SnapshotElement {
    #[serde(rename = "ref")]
    el_ref: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    placeholder: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    href: String,
    #[serde(default)]
    x: i64,
    #[serde(default)]
    y: i64,
}

#[derive(Deserialize)]
pub(crate) struct PageInfoPayload {
    #[serde(default)]
    pub(crate) url: String,
    #[serde(default)]
    pub(crate) title: String,
}

/// 解开 WebView2 `evaluate_script_with_callback` 可能返回的 JSON 字符串或二次编码字符串。
pub(crate) fn unwrap_eval_json<T: for<'a> Deserialize<'a>>(raw: &str) -> Result<T, String> {
    if let Ok(parsed) = serde_json::from_str::<T>(raw) {
        return Ok(parsed);
    }
    if let Ok(inner) = serde_json::from_str::<String>(raw)
        && let Ok(parsed) = serde_json::from_str::<T>(&inner)
    {
        return Ok(parsed);
    }
    Err(format!("Failed to parse browser script output: {raw}"))
}

/// 把 `SNAPSHOT_JS` 返回的 JSON 格式化成给 LLM 阅读的结构化文本，返回 `(文本, url, title)`。
pub(crate) fn format_snapshot(raw_json: &str) -> Result<(String, String, String), String> {
    let snap: SnapshotPayload = unwrap_eval_json(raw_json)?;
    let mut out = String::new();
    out.push_str(&format!("URL: {}\n", snap.url));
    out.push_str(&format!("Title: {}\n", snap.title));
    out.push_str(&format!(
        "Viewport: {}x{}, scroll ({}, {}) / height {}\n",
        snap.viewport.width,
        snap.viewport.height,
        snap.viewport.scroll_x,
        snap.viewport.scroll_y,
        snap.viewport.scroll_height
    ));
    out.push_str("\nInteractive elements:\n");
    if snap.elements.is_empty() {
        out.push_str("(none visible)\n");
    } else {
        for el in &snap.elements {
            let role_part = if el.role.is_empty() || el.role == el.tag {
                el.tag.clone()
            } else {
                format!("{}:{}", el.tag, el.role)
            };
            let mut details = Vec::new();
            if !el.text.is_empty() {
                details.push(format!("{:?}", el.text));
            }
            if !el.placeholder.is_empty() {
                details.push(format!("placeholder={:?}", el.placeholder));
            }
            if !el.value.is_empty() {
                details.push(format!("value={:?}", el.value));
            }
            if !el.href.is_empty() {
                details.push(format!("href={:?}", el.href));
            }
            let summary =
                if details.is_empty() { String::new() } else { format!(" {}", details.join(" ")) };
            out.push_str(&format!(
                "[{}] <{}>{} @({}, {})\n",
                el.el_ref, role_part, summary, el.x, el.y
            ));
        }
    }
    out.push_str("\nVisible text:\n");
    if snap.text.is_empty() {
        out.push_str("(empty)\n");
    } else {
        out.push_str(&snap.text);
        out.push('\n');
    }
    Ok((out, snap.url, snap.title))
}

/// 更新页面 Shadow DOM 覆盖层模式（必须在 UI 线程调用）。
pub(crate) fn sync_overlay_state(webview: &WebView, state: &BrowserControlState) {
    let mode = match state {
        BrowserControlState::Idle => "idle",
        BrowserControlState::AgentControlling { .. } => "controlling",
        BrowserControlState::UserTakeover { .. } => "takeover",
    };
    let js = format!(
        "window.__cdOverlayMode = {mode:?}; window.__claudesktopOverlay && window.__claudesktopOverlay.setState({mode:?});"
    );
    let _ = webview.evaluate_script(&js);
}

pub(crate) fn set_overlay_shield(webview: &WebView, on: bool) {
    let flag = if on { "true" } else { "false" };
    let js = format!(
        "window.__cdOverlayShield = {flag}; window.__claudesktopOverlay && window.__claudesktopOverlay.setShield({flag});"
    );
    let _ = webview.evaluate_script(&js);
}

pub(crate) fn set_hidden_for_capture(webview: &WebView, hidden: bool) {
    let flag = if hidden { "true" } else { "false" };
    let js = format!(
        "window.__claudesktopOverlay && window.__claudesktopOverlay.setHiddenForCapture({flag});"
    );
    let _ = webview.evaluate_script(&js);
}

pub(crate) fn flash_click(webview: &WebView, x: f64, y: f64) {
    let js =
        format!("window.__claudesktopOverlay && window.__claudesktopOverlay.flashClick({x}, {y});");
    let _ = webview.evaluate_script(&js);
}

pub(crate) fn eval_script_rx(
    webview: &WebView,
    js: &str,
) -> oneshot::Receiver<Result<String, String>> {
    let (tx, rx) = oneshot::channel();
    let slot = Arc::new(Mutex::new(Some(tx)));
    let cb_slot = slot.clone();
    if let Err(err) = webview.evaluate_script_with_callback(js, move |raw| {
        if let Some(tx) = cb_slot.lock().unwrap().take() {
            let _ = tx.send(Ok(raw));
        }
    }) && let Some(tx) = slot.lock().unwrap().take()
    {
        let _ = tx.send(Err(format!("evaluate_script failed: {err}")));
    }
    rx
}

#[cfg(target_os = "windows")]
pub(crate) fn call_cdp_rx(
    webview: &WebView,
    method: &str,
    params_json: &str,
) -> oneshot::Receiver<Result<String, String>> {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use windows::core::HSTRING;
    use wry::WebViewExtWindows as _;

    let (tx, rx) = oneshot::channel();
    let slot = Arc::new(Mutex::new(Some(tx)));
    let cb_slot = slot.clone();
    let method_h = HSTRING::from(method);
    let params_h = HSTRING::from(params_json);
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, json| {
        if let Some(tx) = cb_slot.lock().unwrap().take() {
            let _ = tx.send(hr.map(|()| json).map_err(|e| format!("CDP call failed: {e}")));
        }
        Ok(())
    }));
    // SAFETY: `webview.webview()` 返回当前 UI 线程持有的有效 `ICoreWebView2`。
    if let Err(err) =
        unsafe { webview.webview().CallDevToolsProtocolMethod(&method_h, &params_h, &handler) }
        && let Some(tx) = slot.lock().unwrap().take()
    {
        let _ = tx.send(Err(format!("CallDevToolsProtocolMethod failed: {err}")));
    }
    rx
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn call_cdp_rx(
    _webview: &WebView,
    _method: &str,
    _params_json: &str,
) -> oneshot::Receiver<Result<String, String>> {
    let (tx, rx) = oneshot::channel();
    let _ = tx.send(Err("CDP is only supported on Windows WebView2".into()));
    rx
}

pub(crate) fn resolve_target_js(target: &BrowserTarget, focus_element: bool) -> Option<String> {
    let focus_stmt = if focus_element { "el.focus({ preventScroll: true });" } else { "" };
    match target {
        BrowserTarget::Point { .. } => None,
        BrowserTarget::Ref(r) => {
            let r_json = serde_json::to_string(r).unwrap_or_else(|_| "\"\"".into());
            Some(format!(
                r#"(() => {{
                  const ref = {r_json};
                  const el = document.querySelector(`[data-cd-ref="${{CSS.escape(ref)}}"]`);
                  if (!el) return {{ error: `Element ref "${{ref}}" not found (take a fresh browser_snapshot)` }};
                  el.scrollIntoView({{ block: "center", inline: "center", behavior: "instant" }});
                  {focus_stmt}
                  const rect = el.getBoundingClientRect();
                  return {{ x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, desc: ref }};
                }})()"#
            ))
        }
        BrowserTarget::Selector(sel) => {
            let sel_json = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".into());
            Some(format!(
                r#"(() => {{
                  const sel = {sel_json};
                  let el = null;
                  try {{ el = document.querySelector(sel); }} catch (e) {{ return {{ error: `Invalid CSS selector: ${{e}}` }}; }}
                  if (!el) return {{ error: `No element matches selector "${{sel}}"` }};
                  el.scrollIntoView({{ block: "center", inline: "center", behavior: "instant" }});
                  {focus_stmt}
                  const rect = el.getBoundingClientRect();
                  return {{ x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, desc: sel }};
                }})()"#
            ))
        }
    }
}

pub(crate) fn clear_active_js() -> &'static str {
    "(() => { const el = document.activeElement; if (el && 'value' in el) { el.value = ''; el.dispatchEvent(new Event('input', { bubbles: true })); } else if (el && el.isContentEditable) { el.textContent = ''; } })()"
}

pub(crate) fn scroll_js(delta_x: f64, delta_y: f64, target: Option<&BrowserTarget>) -> String {
    let target_json = match target {
        Some(BrowserTarget::Ref(r)) => serde_json::json!({ "kind": "ref", "value": r }),
        Some(BrowserTarget::Selector(s)) => serde_json::json!({ "kind": "selector", "value": s }),
        _ => serde_json::Value::Null,
    };
    format!(
        r#"(() => {{
          const t = {target_json};
          let el = null;
          if (t && t.kind === "ref") el = document.querySelector(`[data-cd-ref="${{CSS.escape(t.value)}}"]`);
          else if (t && t.kind === "selector") el = document.querySelector(t.value);
          if (t && !el) return {{ error: `Target not found: ${{t.value}}` }};
          if (el) el.scrollBy({{ left: {delta_x}, top: {delta_y}, behavior: "instant" }});
          else window.scrollBy({{ left: {delta_x}, top: {delta_y}, behavior: "instant" }});
          return {{
            url: location.href || "",
            title: document.title || "",
            scrollX: Math.round(window.scrollX || 0),
            scrollY: Math.round(window.scrollY || 0),
            scrollHeight: document.documentElement ? (document.documentElement.scrollHeight || 0) : 0,
          }};
        }})()"#
    )
}

pub(crate) fn parse_scroll_result(raw: &str, delta_x: f64, delta_y: f64) -> BrowserResponse {
    #[derive(Deserialize)]
    struct ScrollRes {
        error: Option<String>,
        #[serde(default)]
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default, rename = "scrollX")]
        sx: i64,
        #[serde(default, rename = "scrollY")]
        sy: i64,
        #[serde(default, rename = "scrollHeight")]
        sh: i64,
    }
    match unwrap_eval_json::<ScrollRes>(raw) {
        Ok(r) if r.error.is_some() => BrowserResponse::Err(r.error.unwrap_or_default()),
        Ok(r) => BrowserResponse::Ok {
            text: format!(
                "Scrolled by ({delta_x:.0}, {delta_y:.0}). Position: ({}, {}) / height {}\nURL: {}\nTitle: {}",
                r.sx, r.sy, r.sh, r.url, r.title
            ),
            url: r.url,
            title: r.title,
            image: None,
        },
        Err(e) => BrowserResponse::Err(e),
    }
}

pub(crate) fn parse_point_result(raw: &str) -> Result<(f64, f64, String), String> {
    #[derive(Deserialize)]
    struct PointRes {
        error: Option<String>,
        x: Option<f64>,
        y: Option<f64>,
        desc: Option<String>,
    }
    let parsed: PointRes = unwrap_eval_json(raw)?;
    if let Some(err) = parsed.error {
        return Err(err);
    }
    match (parsed.x, parsed.y) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => {
            Ok((x, y, parsed.desc.unwrap_or_else(|| "element".into())))
        }
        _ => Err("Target element has no bounding box".into()),
    }
}

/// 按键名称 → CDP `Input.dispatchKeyEvent` 所需的 `(code, key, windowsVirtualKeyCode)`。
pub(crate) fn key_event_params(key: &str) -> (String, String, i32) {
    match key.trim() {
        "Enter" | "Return" => ("Enter".into(), "Enter".into(), 13),
        "Tab" => ("Tab".into(), "Tab".into(), 9),
        "Escape" | "Esc" => ("Escape".into(), "Escape".into(), 27),
        "Backspace" => ("Backspace".into(), "Backspace".into(), 8),
        "Delete" | "Del" => ("Delete".into(), "Delete".into(), 46),
        "ArrowUp" | "Up" => ("ArrowUp".into(), "ArrowUp".into(), 38),
        "ArrowDown" | "Down" => ("ArrowDown".into(), "ArrowDown".into(), 40),
        "ArrowLeft" | "Left" => ("ArrowLeft".into(), "ArrowLeft".into(), 37),
        "ArrowRight" | "Right" => ("ArrowRight".into(), "ArrowRight".into(), 39),
        "Home" => ("Home".into(), "Home".into(), 36),
        "End" => ("End".into(), "End".into(), 35),
        "PageUp" => ("PageUp".into(), "PageUp".into(), 33),
        "PageDown" => ("PageDown".into(), "PageDown".into(), 34),
        "Space" | " " => ("Space".into(), " ".into(), 32),
        other => {
            let mut chars = other.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                let vk = ch.to_ascii_uppercase() as i32;
                let code = if ch.is_ascii_alphabetic() {
                    format!("Key{}", ch.to_ascii_uppercase())
                } else if ch.is_ascii_digit() {
                    format!("Digit{ch}")
                } else {
                    other.to_string()
                };
                return (code, other.to_string(), vk);
            }
            (other.to_string(), other.to_string(), 0)
        }
    }
}

pub(crate) fn dispatch_cdp_click_rxs(
    webview: &WebView,
    x: f64,
    y: f64,
) -> Vec<oneshot::Receiver<Result<String, String>>> {
    let move_params = serde_json::json!({ "type": "mouseMoved", "x": x, "y": y }).to_string();
    let press_params = serde_json::json!({
        "type": "mousePressed",
        "x": x,
        "y": y,
        "button": "left",
        "clickCount": 1
    })
    .to_string();
    let release_params = serde_json::json!({
        "type": "mouseReleased",
        "x": x,
        "y": y,
        "button": "left",
        "clickCount": 1
    })
    .to_string();
    vec![
        call_cdp_rx(webview, "Input.dispatchMouseEvent", &move_params),
        call_cdp_rx(webview, "Input.dispatchMouseEvent", &press_params),
        call_cdp_rx(webview, "Input.dispatchMouseEvent", &release_params),
    ]
}

pub(crate) fn dispatch_cdp_key_rxs(
    webview: &WebView,
    key: &str,
) -> Vec<oneshot::Receiver<Result<String, String>>> {
    let (code, key_name, vk) = key_event_params(key);
    let down_params = serde_json::json!({
        "type": "rawKeyDown",
        "key": key_name,
        "code": code,
        "windowsVirtualKeyCode": vk,
    })
    .to_string();
    let up_params = serde_json::json!({
        "type": "keyUp",
        "key": key_name,
        "code": code,
        "windowsVirtualKeyCode": vk,
    })
    .to_string();
    let mut rxs = vec![call_cdp_rx(webview, "Input.dispatchKeyEvent", &down_params)];
    if key.chars().count() == 1 && key != " " {
        let char_params = serde_json::json!({ "type": "char", "text": key }).to_string();
        rxs.push(call_cdp_rx(webview, "Input.dispatchKeyEvent", &char_params));
    }
    rxs.push(call_cdp_rx(webview, "Input.dispatchKeyEvent", &up_params));
    rxs
}

pub(crate) fn build_screenshot_response(
    raw_json: &str,
    url: String,
    title: String,
) -> BrowserResponse {
    use base64::Engine as _;
    #[derive(Deserialize)]
    struct CaptureRes {
        data: Option<String>,
    }
    let parsed = match serde_json::from_str::<CaptureRes>(raw_json) {
        Ok(p) => p,
        Err(err) => return BrowserResponse::Err(format!("Invalid screenshot payload: {err}")),
    };
    let Some(b64) = parsed.data else {
        return BrowserResponse::Err("Screenshot returned no image data".into());
    };
    let bytes = match base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
        Ok(b) => b,
        Err(err) => return BrowserResponse::Err(format!("Invalid base64 screenshot: {err}")),
    };
    match claudesktop_core::image_prep::prepare(
        "screenshot.png",
        &bytes,
        claudesktop_core::image_prep::Quality::Standard,
    ) {
        Ok(prep) => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&prep.bytes);
            let text = format!(
                "Captured screenshot ({}x{}) of {} ({})",
                prep.width, prep.height, title, url
            );
            BrowserResponse::Ok {
                text,
                url,
                title,
                image: Some(PromptImage { media_type: prep.media_type, data: encoded }),
            }
        }
        Err(err) => BrowserResponse::Err(format!("Failed to prepare screenshot: {err}")),
    }
}

pub(crate) fn parse_cdp_eval(raw: &str, url: String, title: String) -> BrowserResponse {
    let val: serde_json::Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(err) => {
            return BrowserResponse::Err(format!("Invalid Runtime.evaluate response: {err}"));
        }
    };
    if let Some(exc) = val.get("exceptionDetails") {
        let msg = exc["exception"]["description"]
            .as_str()
            .or_else(|| exc["text"].as_str())
            .unwrap_or("JavaScript exception");
        return BrowserResponse::Err(msg.to_string());
    }
    let result = &val["result"];
    let formatted = if let Some(v) = result.get("value") {
        serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
    } else if let Some(desc) = result.get("description").and_then(|v| v.as_str()) {
        desc.to_string()
    } else {
        result["type"].as_str().unwrap_or("undefined").to_string()
    };
    BrowserResponse::Ok { text: formatted, url, title, image: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_snapshot_renders_elements_and_text() {
        let json = serde_json::json!({
            "url": "https://example.com",
            "title": "Example Domain",
            "viewport": { "width": 800, "height": 600, "scrollX": 0, "scrollY": 120, "scrollHeight": 1800 },
            "elements": [
                { "ref": "e1", "tag": "a", "role": "", "text": "More info", "placeholder": "", "value": "", "href": "https://iana.org", "x": 120, "y": 240 },
                { "ref": "e2", "tag": "input", "role": "text", "text": "", "placeholder": "Search", "value": "rust", "href": "", "x": 300, "y": 80 }
            ],
            "text": "Example Domain\nThis domain is for use in examples."
        })
        .to_string();
        let (formatted, url, title) = format_snapshot(&json).unwrap();
        assert_eq!(url, "https://example.com");
        assert_eq!(title, "Example Domain");
        assert!(formatted.contains("Viewport: 800x600, scroll (0, 120) / height 1800"));
        assert!(formatted.contains("[e1] <a> \"More info\" href=\"https://iana.org\" @(120, 240)"));
        assert!(
            formatted
                .contains("[e2] <input:text> placeholder=\"Search\" value=\"rust\" @(300, 80)")
        );
        assert!(formatted.contains("This domain is for use in examples."));
    }

    #[test]
    fn key_event_params_maps_navigation_and_ascii_keys() {
        assert_eq!(key_event_params("Enter"), ("Enter".into(), "Enter".into(), 13));
        assert_eq!(key_event_params("ArrowDown"), ("ArrowDown".into(), "ArrowDown".into(), 40));
        assert_eq!(key_event_params("a"), ("KeyA".into(), "a".into(), 65));
        assert_eq!(key_event_params("5"), ("Digit5".into(), "5".into(), 53));
    }

    #[test]
    fn cdp_eval_formats_value_and_exceptions() {
        let ok = parse_cdp_eval(
            r#"{"result":{"type":"number","value":42}}"#,
            "https://a.com".into(),
            "A".into(),
        );
        assert!(matches!(ok, BrowserResponse::Ok { text, .. } if text == "42"));

        let err = parse_cdp_eval(
            r#"{"result":{},"exceptionDetails":{"text":"Uncaught","exception":{"description":"ReferenceError: x is not defined"}}}"#,
            "https://a.com".into(),
            "A".into(),
        );
        assert!(matches!(err, BrowserResponse::Err(msg) if msg.contains("ReferenceError")));
    }
}
