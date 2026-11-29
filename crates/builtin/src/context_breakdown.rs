//! 上下文用量的五类拆分：系统提示词 / 工具定义 / 文件 / 对话 / 记忆。
//!
//! 除对话外都是本地估算（[`compact::estimate_text`] 同一口径）。对话优先取
//! 「端点报告的真实总量 − 其余四类」的残差；本地估算超过真实总量时按比例缩回去，
//! 保证五类之和不超过实际占用，点阵不会画出格。

use crate::compact::{estimate_text, estimate_tokens};
use crate::prompt::chat_system_prompt;
use crate::{ChatMessage, SessionState, ToolSpec};
use claudesktop_core::{ContextBreakdown, ContextFileUsage, SessionKind};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 悬停卡最多列出这么多文件；多出来的并成一行「其他 N 个文件」，合计仍然对得上。
pub(crate) const MAX_FILES: usize = 10;

/// 一批工具定义的 token 估算（量的是真正要发出去的 JSON）。
pub(crate) fn estimate_specs(specs: &[ToolSpec]) -> u64 {
    specs
        .iter()
        .map(|spec| estimate_text(&serde_json::to_string(&**spec).unwrap_or_default()))
        .sum()
}

/// 一个会话此刻的上下文拆分。
///
/// `messages` 是刚发出去的那份（含开头的 system 消息）；`tools` 是本步声明的工具定义估算；
/// `real` 是端点报告的上下文总量（输入 + 输出），不知道时传 0。
pub(crate) fn of_state(
    state: &SessionState,
    messages: &[ChatMessage],
    tools: u64,
    real: u64,
) -> ContextBreakdown {
    let (system_text, memory_text) = system_texts(state);
    let memory = estimate_text(&memory_text);
    let mut scanned = scan(messages, &state.cwd);
    // 只有系统消息（还没聊过）时，端点报出来的总量对不上的部分不该算进「对话」
    let has_history = scanned.history_tokens > 0;
    let mut breakdown = ContextBreakdown {
        // 聊天的系统提示词把记忆也写在里面：系统这一类扣掉记忆那份
        system_prompt: estimate_text(&system_text)
            .saturating_sub(if state.kind == SessionKind::Chat { memory } else { 0 }),
        tools,
        memory: memory.saturating_add(scanned.memory_inline),
        conversation: scanned
            .history_tokens
            .saturating_sub(scanned.file_tokens)
            .saturating_sub(scanned.memory_inline),
        files: std::mem::take(&mut scanned.files),
        conversation_estimated: real > 0,
    };
    align(&mut breakdown, real);
    if !has_history {
        breakdown.conversation = 0;
    }
    breakdown
}

/// 压缩后用历史估算一份（没有真实总量可对账）。
pub(crate) fn after_compact(state: &SessionState, tools: u64) -> ContextBreakdown {
    of_state(state, &state.history, tools, 0)
}

/// 系统提示词正文与其中的记忆节（聊天提示词里记忆是拼在正文末尾的）。
fn system_texts(state: &SessionState) -> (String, String) {
    if state.kind == SessionKind::Chat {
        let memory =
            claudesktop_core::memory::prompt_section(&[], &state.memory_global).unwrap_or_default();
        let system = chat_system_prompt(
            state.web,
            state.restored,
            state.summary.as_deref(),
            &state.instructions,
            &state.memory_global,
        );
        (system, memory)
    } else {
        let mut system = String::new();
        let mut memory = String::new();
        for (name, text) in state.code_sections(true) {
            if name == "memory" {
                memory = text;
            } else {
                system.push_str(&text);
                system.push_str("\n\n");
            }
        }
        (system, memory)
    }
}

struct Scanned {
    files: Vec<ContextFileUsage>,
    file_tokens: u64,
    /// 用户消息尾部 `<memory-context>` 里的 token（归记忆类）
    memory_inline: u64,
    /// 除 system 消息外全部内容的估算（对话 + 文件 + 内联记忆）
    history_tokens: u64,
}

/// 扫一遍要发出去的消息：read_file 的结果按路径聚合，附件的内联文本按文件名，
/// 用户消息尾部的 `<memory-context>` 单独记。
fn scan(messages: &[ChatMessage], cwd: &Path) -> Scanned {
    let mut read_paths: HashMap<String, String> = HashMap::new();
    let mut by_path: HashMap<String, u64> = HashMap::new();
    let mut memory_inline = 0u64;
    let mut history_tokens = 0u64;

    for message in messages {
        if message.role == "system" {
            continue;
        }
        history_tokens += estimate_tokens(std::slice::from_ref(message));
        // 先记下每次 read_file 的路径：结果那条 tool 消息只有 call id
        for call in &message.tool_calls {
            if call.function.name != "read_file" {
                continue;
            }
            let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
            else {
                continue;
            };
            if let Some(path) =
                args.get("path").or_else(|| args.get("file_path")).and_then(|path| path.as_str())
            {
                read_paths.insert(call.id.clone(), display_name(path, cwd));
            }
        }
        if message.role == "tool"
            && let Some(name) = message.tool_call_id.as_ref().and_then(|id| read_paths.get(id))
        {
            let tokens = estimate_tokens(std::slice::from_ref(message));
            *by_path.entry(name.clone()).or_default() += tokens;
        }
        for part in &message.parts {
            let crate::ContentPart::Text(text) = part else {
                continue;
            };
            for (name, content) in attachments(text) {
                *by_path.entry(name).or_default() += estimate_text(&content);
            }
            memory_inline +=
                estimate_text(&inside_blocks(text, "<memory-context>", "</memory-context>"));
        }
    }

    let mut files: Vec<ContextFileUsage> =
        by_path.into_iter().map(|(name, tokens)| ContextFileUsage { name, tokens }).collect();
    files.sort_by(|a, b| b.tokens.cmp(&a.tokens).then(a.name.cmp(&b.name)));
    let file_tokens = files.iter().map(|file| file.tokens).sum();
    if files.len() > MAX_FILES {
        let rest: Vec<ContextFileUsage> = files.split_off(MAX_FILES);
        let tokens = rest.iter().map(|file| file.tokens).sum();
        files.push(ContextFileUsage { name: format!("其他 {} 个文件", rest.len()), tokens });
    }

    Scanned { files, file_tokens, memory_inline, history_tokens }
}

/// 把本地四类估出来的占用对齐到端点的真实总量：超了按比例缩，没超就把差额记进对话。
fn align(breakdown: &mut ContextBreakdown, real: u64) {
    if real == 0 {
        return;
    }
    let known =
        breakdown.system_prompt + breakdown.tools + breakdown.files_total() + breakdown.memory;
    if known > real {
        let part = |tokens: u64| tokens.saturating_mul(real) / known;
        breakdown.system_prompt = part(breakdown.system_prompt);
        breakdown.tools = part(breakdown.tools);
        breakdown.memory = part(breakdown.memory);
        for file in &mut breakdown.files {
            file.tokens = part(file.tokens);
        }
        // 缩完变成 0 的文件不再占一行（不然卡片里会出现一排 0）
        breakdown.files.retain(|file| file.tokens > 0);
        let scaled =
            breakdown.system_prompt + breakdown.tools + breakdown.files_total() + breakdown.memory;
        breakdown.conversation = real.saturating_sub(scaled);
    } else {
        breakdown.conversation = real - known;
    }
    breakdown.conversation_estimated = true;
}

/// `<attachment name="…">` 块：返回（展示名, 正文）。
fn attachments(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<attachment ") {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let head = &rest[start..start + end + 1];
        let name = head
            .split_once("name=\"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(name, _)| name.to_string())
            .unwrap_or_else(|| "附件".into());
        let body_start = start + end + 1;
        let Some(close) = rest[body_start..].find("</attachment>") else {
            break;
        };
        let body = &rest[body_start..body_start + close];
        out.push((name, body.trim_start_matches('\n').to_string()));
        rest = &rest[body_start + close + "</attachment>".len()..];
    }
    out
}

/// 标签之间的内容（多处取并集）。
fn inside_blocks(text: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let body = &rest[start + open.len()..];
        let Some(end) = body.find(close) else {
            break;
        };
        out.push_str(&body[..end]);
        rest = &body[end + close.len()..];
    }
    out
}

/// 相对工作目录的路径（分隔符统一成 `/`）；不在目录下就原样。
fn display_name(path: &str, cwd: &Path) -> String {
    let path = PathBuf::from(path);
    let rel = path.strip_prefix(cwd).unwrap_or(&path);
    let text = rel.to_string_lossy().replace('\\', "/");
    if text.is_empty() { path.to_string_lossy().into_owned() } else { text }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FunctionCall, ToolCall};

    fn message(role: &str, text: &str) -> ChatMessage {
        ChatMessage::new(role, text)
    }

    fn read_call(id: &str, path: &str) -> ChatMessage {
        ChatMessage::assistant_tool_calls(
            String::new(),
            vec![ToolCall {
                id: id.into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: format!(r#"{{"path":"{path}"}}"#),
                },
            }],
        )
    }

    fn tool_result(id: &str, text: &str) -> ChatMessage {
        ChatMessage::tool_result(id.into(), text.into())
    }

    #[core::prelude::v1::test]
    fn files_and_attachments_are_counted_separately() {
        let cwd = Path::new("/w");
        let attached = "<attachment name=\"notes.md\">\nhello attachment\n</attachment>\n\n问题";
        let messages = vec![
            message("system", "ignored"),
            message("user", attached),
            read_call("c1", "/w/src/main.rs"),
            tool_result("c1", "fn main() {}"),
        ];
        let scanned = scan(&messages, cwd);
        assert_eq!(scanned.files.len(), 2);
        let names: Vec<&str> = scanned.files.iter().map(|file| file.name.as_str()).collect();
        assert!(names.contains(&"src/main.rs"));
        assert!(names.contains(&"notes.md"));
        assert!(scanned.file_tokens > 0);
        // 文件内容不算对话：两者加起来不超过整段历史的估算
        assert!(scanned.history_tokens >= scanned.file_tokens);
    }

    #[core::prelude::v1::test]
    fn many_files_fold_into_one_row() {
        let mut messages = Vec::new();
        for i in 0..(MAX_FILES + 3) {
            let path = format!("/w/f{i}.rs");
            messages.push(read_call(&format!("c{i}"), &path));
            messages.push(tool_result(&format!("c{i}"), "x"));
        }
        let scanned = scan(&messages, Path::new("/w"));
        assert_eq!(scanned.files.len(), MAX_FILES + 1);
        assert_eq!(scanned.files.last().unwrap().name, "其他 3 个文件");
        assert_eq!(scanned.files.iter().map(|f| f.tokens).sum::<u64>(), scanned.file_tokens);
    }

    #[core::prelude::v1::test]
    fn conversation_is_the_residual_and_never_overflows() {
        let mut parts = ContextBreakdown {
            system_prompt: 1_000,
            tools: 500,
            memory: 200,
            files: vec![ContextFileUsage { name: "a.rs".into(), tokens: 300 }],
            conversation: 0,
            conversation_estimated: true,
        };
        align(&mut parts, 4_000);
        assert_eq!(parts.total(), 4_000);
        assert_eq!(parts.conversation, 2_000);

        // 本地估多了：按比例缩放，五类合计严格等于真实总量
        let mut over = ContextBreakdown {
            system_prompt: 5_000,
            tools: 3_000,
            memory: 1_000,
            files: vec![
                ContextFileUsage { name: "a.rs".into(), tokens: 1_000 },
                ContextFileUsage { name: "tiny.rs".into(), tokens: 1 },
            ],
            conversation: 7_000,
            conversation_estimated: true,
        };
        align(&mut over, 5_000);
        assert_eq!(over.total(), 5_000);
        // 取整丢的几 token 落回对话，合计仍然对得上
        assert_eq!(over.conversation, 4);
        assert_eq!(over.system_prompt, 2_499);
        // 缩成 0 的文件不再占一行
        assert_eq!(over.files.len(), 1);
        assert_eq!(over.files[0].name, "a.rs");
    }

    #[core::prelude::v1::test]
    fn memory_blocks_are_inside_their_markers() {
        let text = "<memory-context>\nremember\n</memory-context> 正文";
        assert_eq!(inside_blocks(text, "<memory-context>", "</memory-context>"), "\nremember\n");
        assert_eq!(attachments(text).len(), 0);
    }
}
