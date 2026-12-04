//! 内置浏览器操控协议（内核与桌面 UI 之间的边界）。
//!
//! 桌面端的 WebView2（`wry`）必须运行在 UI 线程上；内核的工具循环运行在后台工作线程里，
//! 两者通过 [`BrowserDriver`] 同步接口解耦：内核调用 `execute` 阻塞等待页面操作结果，
//! 若期间用户点击「接管」，`execute` 立刻返回 [`BrowserResponse::TakenOver`]，随后内核调用
//! `wait_takeover` 挂起当前工具调用，直到用户点击「交还 Agent」或「停止」。

use crate::PromptImage;
use serde::{Deserialize, Serialize};

/// 内置浏览器的当前控制权归属。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BrowserControlState {
    /// 空闲：用户自由浏览，无边框光效与控制气泡
    #[default]
    Idle,
    /// Agent 控制中：显示蓝色边缘光效、顶部「Agent 控制中」气泡、底部「接管」气泡
    AgentControlling { session: String, action: String },
    /// 用户接管中：蓝色光效与点击拦截收起，用户可自由操作网页，底部显示「交还 Agent / 停止」
    UserTakeover { session: String },
}

impl BrowserControlState {
    pub fn is_controlling(&self) -> bool {
        matches!(self, Self::AgentControlling { .. })
    }

    pub fn is_takeover(&self) -> bool {
        matches!(self, Self::UserTakeover { .. })
    }

    pub fn session(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::AgentControlling { session, .. } | Self::UserTakeover { session } => {
                Some(session.as_str())
            }
        }
    }
}

/// 网页元素或坐标定位目标。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserTarget {
    /// 最近一次 `browser_snapshot` 分配的元素引用（如 `"e1"`）
    Ref(String),
    /// CSS 选择器
    Selector(String),
    /// 视口相对坐标（CSS 像素）
    Point { x: f64, y: f64 },
}

/// 内核下发给内置浏览器的单步指令。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum BrowserCommand {
    /// 导航到指定 URL；`None` 表示不跳转、直接激活/打开侧栏并返回当前页面快照
    Navigate { url: Option<String> },
    /// 提取当前页面的可交互元素索引（`[e1]`..）与可见文本快照
    Snapshot,
    /// 截取当前视口或整页 PNG 截图
    Screenshot { full_page: bool },
    /// 点击指定元素或坐标
    Click { target: BrowserTarget },
    /// 输入文本（可选先定位聚焦、清空旧内容、末尾按回车提交）
    Type { target: Option<BrowserTarget>, text: String, clear: bool, submit: bool },
    /// 发送单个按键（如 `Enter`、`Escape`、`Tab`、`ArrowDown`）
    PressKey { key: String },
    /// 滚动页面或目标容器
    Scroll { delta_x: f64, delta_y: f64, target: Option<BrowserTarget> },
    /// 在页面上下文执行 JavaScript 表达式并取回结果
    Eval { script: String },
    /// 浏览器历史后退
    Back,
    /// 浏览器历史前进
    Forward,
    /// 刷新当前页面
    Reload,
}

/// 单步浏览器指令的执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserResponse {
    Ok {
        text: String,
        url: String,
        title: String,
        image: Option<PromptImage>,
    },
    Err(String),
    /// 执行期间（或紧邻的上一刻）用户点击了「接管」打断 Agent
    TakenOver,
}

/// 用户接管操作后的去向。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserTakeoverResolution {
    /// 用户操作完毕，点击「交还 Agent」继续当前任务
    HandBack { url: String, title: String, note: Option<String> },
    /// 用户在接管态点击「停止」，或关闭了浏览器面板 / 中断了本轮
    Stop,
}

/// 进程内内置浏览器驱动接口（由桌面端实现并注入 [`BuiltinConfig`]）。
pub trait BrowserDriver: Send + Sync + 'static {
    /// 执行一条浏览器指令并阻塞等待结果；若 `stopped()` 为真或被用户接管应及时返回。
    fn execute(
        &self,
        session: &str,
        action_label: &str,
        cmd: BrowserCommand,
        stopped: &dyn Fn() -> bool,
    ) -> BrowserResponse;

    /// 在 `execute` 返回 [`BrowserResponse::TakenOver`] 后调用，阻塞等待用户「交还 Agent」或「停止」。
    fn wait_takeover(&self, session: &str, stopped: &dyn Fn() -> bool)
    -> BrowserTakeoverResolution;

    /// 会话轮次结束、取消或关闭时归还浏览器的控制权。
    fn release(&self, session: &str);
}

impl std::fmt::Debug for dyn BrowserDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BrowserDriver(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_state_helpers_match_variants() {
        let idle = BrowserControlState::Idle;
        assert!(!idle.is_controlling());
        assert!(!idle.is_takeover());
        assert_eq!(idle.session(), None);

        let controlling = BrowserControlState::AgentControlling {
            session: "s1".into(),
            action: "打开网页".into(),
        };
        assert!(controlling.is_controlling());
        assert!(!controlling.is_takeover());
        assert_eq!(controlling.session(), Some("s1"));

        let takeover = BrowserControlState::UserTakeover { session: "s1".into() };
        assert!(!takeover.is_controlling());
        assert!(takeover.is_takeover());
        assert_eq!(takeover.session(), Some("s1"));
    }

    #[test]
    fn control_state_roundtrips_json() {
        let state = BrowserControlState::AgentControlling {
            session: "builtin-1".into(),
            action: "点击 e3".into(),
        };
        let encoded = serde_json::to_string(&state).unwrap();
        let decoded: BrowserControlState = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, state);
    }
}
