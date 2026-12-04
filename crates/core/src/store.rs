//! 会话持久化：每个会话一份追加式事件日志，内核 / UI 重启后可重放恢复。
//!
//! 目录布局（`<data>/sessions/`）：
//! - `<id>.json`  —— [`SessionMeta`]，整体覆写（先写临时文件再改名）；列表只读这些小文件
//! - `<id>.jsonl` —— 每行一条 [`Record`]，只追加
//!
//! 记录的是**内核事件**而不是界面状态：恢复时把事件按序重放回 UI 的
//! 同一套映射逻辑，任何内核（ACP / 自研）都不用另写序列化。
//! 流式文本块在写入前合并，避免一个 token 一行。

use crate::KernelEvent;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 合并中的文本超过这个长度就先落盘（降低崩溃时的丢失量）。
const COALESCE_LIMIT: usize = 4096;

/// 会话类型（见「设计说明-聊天与Code分离.md」）。
///
/// 建好就定，和 [`crate::Kernel`] 一样：空会话可以换，发过第一条消息就固定。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    /// 写代码：有工作目录、全套工具和权限（加这一项之前的会话都是它）
    #[default]
    Code,
    /// 纯聊天：没有工作目录，只有联网和全局记忆
    Chat,
}

impl SessionKind {
    /// 是不是 Code 会话（序列化时省略这个默认值）。
    pub fn is_code(&self) -> bool {
        *self == Self::Code
    }
}

/// 会话元信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    /// 本地会话 ID（与内核的 sessionId 无关）
    pub id: String,
    pub title: String,
    /// 会话工作目录（侧栏按它分组）
    pub cwd: PathBuf,
    /// 内核启动命令 / 标识，恢复续聊时用来判断是不是同一个 agent
    pub agent: String,
    /// 内核侧会话 ID（ACP sessionId），续聊（`session/resume` / `session/load`）用
    #[serde(default)]
    pub kernel_session_id: Option<String>,
    /// 用过的全部内核会话 ID（自研内核每次续接都换一个）：用量网关的日志按它对回这个会话
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kernel_sessions: Vec<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
    /// 归档了：侧栏不列在项目 / 日期分组里，收进末尾的「已归档」
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// 任务：建立时没有为它选过文件夹（只在默认目录里跑），侧栏归到「任务」区。
    /// 老元信息没有这一项，读成 false（留在项目区，和加这一项之前一样）
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub task: bool,
    /// 会话跑在自己的 git worktree 里（`cwd` 就是 worktree 目录），见 [`WorktreeMeta`]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<WorktreeMeta>,
    /// 会话类型；老元信息没有这一项，读成 [`SessionKind::Code`]
    #[serde(default, skip_serializing_if = "SessionKind::is_code")]
    pub kind: SessionKind,
    /// 聊天会话的「联网」开关（会话级，重开应用后还是用户选的那样）；Code 会话 / 老元信息为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<bool>,
    /// 会话选中的权限模式 ID；老记录未保存，按内核默认模式处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// 还没发出去的排队消息：应用退出 / 崩溃后重开还接着发（见界面 `Session::queued`）。
    /// 只在内存里排队的会话也要靠它保住这一串待办。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<QueuedPromptMeta>,
    /// Agent 托管的子会话归属（普通用户会话为 None；老元信息读成 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
}

/// Agent 托管子会话的归属：哪个主会话的哪次工具调用开的，用户不能操作它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOrigin {
    /// 父会话的持久化 ID（[`SessionMeta::id`]）
    pub parent_id: String,
    /// 角色名（general-purpose / explore / 插件角色）
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// 触发创建它的父会话工具调用 ID（父会话卡片点击跳转用）
    pub call_id: String,
    /// 只读托管标记（true = 用户不可操作）
    #[serde(default = "default_true")]
    pub managed: bool,
}

fn default_true() -> bool {
    true
}

/// 排队消息的落盘形态（界面重建时再变回可发送的 `UserPrompt`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedPromptMeta {
    pub text: String,
    /// 图片附件（base64，和发送时同一份数据）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<QueuedImageMeta>,
    /// 聊天会话的文本附件（内容原样存，重开后还能退回输入框）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<crate::attach::TextAttachment>,
}

/// 排队消息里的一张图片。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedImageMeta {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// 如 `image/png`
    pub media_type: String,
    /// base64 编码的图片字节
    pub data: String,
}

/// 会话的 git worktree：[`SessionMeta::cwd`] 是检出目录，这里记它从哪个仓库、哪个分支分出来。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeMeta {
    /// 主仓库根目录：侧栏按它分组，项目记忆 / 权限规则也按它算
    pub repo: PathBuf,
    /// 这个 worktree 的分支（`claudesktop/<月日-时分>-<3 位随机>`）
    pub branch: String,
    /// 从哪儿分出来的（分支名，游离 HEAD 时是提交号）：合并目标、「领先几个提交」都按它算
    pub base: String,
}

impl WorktreeMeta {
    /// 侧栏上给用户看的「仓库名」。
    pub fn repo_name(&self) -> String {
        self.repo.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
    }
}

impl SessionMeta {
    /// 记下当前的内核会话 ID（也进 [`SessionMeta::kernel_sessions`]）。
    pub fn set_kernel_session(&mut self, id: Option<String>) {
        if let Some(id) = &id
            && !self.kernel_sessions.contains(id)
        {
            self.kernel_sessions.push(id.clone());
        }
        self.kernel_session_id = id;
    }
}

/// 日志里的一条记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Record {
    /// 用户发出的一轮消息；`images` 为图片附件的绝对路径（资产目录里）
    User {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<String>,
        /// 实际发给内核的文字（插件的斜杠命令展开后的全文）；和 `text` 一样时不记。
        /// 界面显示 `text`，重建上下文用 [`Record::sent_text`]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent: Option<String>,
    },
    /// 内核事件（只记对话内容相关的，见 [`Record::worth_keeping`]）
    Event { event: KernelEvent },
    /// 用户对某条权限请求的应答（展示名，如「Yes」「已取消」）
    PermissionResolved { id: u64, label: String },
    /// 用户对某次提问（`ask_user`）的应答；没答上（取消 / 自己说 / 让模型定）也记
    QuestionAnswered { id: u64, answer: crate::QuestionAnswer },
    /// 一轮结束时的统计：时间、模型、token 用量、这一轮用了多久
    /// （首页用量概览用；重放时挂到这一轮的回复下面）。
    /// 内核没报告模型 / 用量时对应字段为空 / 0；旧日志没有用时
    Turn {
        at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
        /// 这一轮结束时上下文里的 token（输入框旁的上下文用量；内核不报告时为空）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_tokens: Option<u64>,
        /// 分叉自父会话的历史轮次：界面重放照常显示用时与上下文，用量汇总不再重复计数
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        forked: bool,
    },
    /// 一段思考想了多久（思考收尾时记下；重放时挂到它前面最近的思考块上）
    Thought { elapsed_ms: u64 },
    /// 内核改了一个文件（检查点）：改之前 / 之后的内容存成 blob（[`SessionStore::save_blob`]），
    /// 这里只记哈希，None = 文件不存在。它前面最近的一条用户消息就是它所属的那一轮
    FileChanged {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
        /// 审查页写的（见 [`crate::review`]）：写完以后这一轮 `diff(base, head)` 里处于「已撤回」的块；
        /// agent 写的、回退写的为 None
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reverted: Option<Vec<crate::review::HunkRange>>,
    },
    /// 旧版回退记录。`turn` 从 0 数，只算有效的 `User` 记录。
    Rewind { turn: usize, conversation: bool, files: usize, prompt: String },
    /// 回到第 `turn` 条有效用户消息之前（从 0 数，包含已注入的插话）。
    /// `conversation` 为真时从该消息起作废，`files` 和 `prompt` 用于重放时显示备注。
    RewindMessage { turn: usize, conversation: bool, files: usize, prompt: String },
    /// 内核把 `tool_search` 加载的工具额外声明给了模型（见「方案-内核提速.md」阶段 2）。
    /// `names` 是加载后额外声明的工具名；续接时内核照着它把这份名单还回去，
    /// 免得模型手里的工具和日志里记的对不上。不产生消息，也不进上下文。
    ToolLoadout {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        names: Vec<String>,
    },
}

impl Record {
    /// 用户消息（不带附件、发出去的就是原文）。
    pub fn user(text: impl Into<String>) -> Self {
        Self::User { text: text.into(), images: Vec::new(), sent: None }
    }

    /// 正文里显示的用户消息原文，含已注入的插话。
    pub fn user_message(&self) -> Option<&str> {
        match self {
            Self::User { text, .. }
            | Self::Event { event: KernelEvent::SteerInjected { text } } => Some(text),
            _ => None,
        }
    }

    /// 这条记录会不会开启新的一轮（与桌面端 `ChatItem::starts_turn` 一一对应）。
    pub fn starts_turn(&self) -> bool {
        matches!(
            self,
            Self::User { .. }
                | Self::Event {
                    event: KernelEvent::SteerInjected { .. }
                        | KernelEvent::BackgroundResumed { .. }
                        | KernelEvent::SubagentResumed { .. }
                        | KernelEvent::GoalResumed { .. }
                }
        )
    }

    pub(crate) fn rewind_target(&self) -> Option<RewindTarget> {
        match self {
            Self::Rewind { turn, conversation: true, .. } => Some(RewindTarget::Ordinary(*turn)),
            Self::RewindMessage { turn, conversation: true, .. } => {
                Some(RewindTarget::Message(*turn))
            }
            _ => None,
        }
    }

    /// 用户消息实际发给内核的文字（命令展开后的全文，没展开过就是原文）；不是用户消息时为 None。
    pub fn sent_text(&self) -> Option<&str> {
        match self {
            Self::User { text, sent, .. } => Some(sent.as_deref().unwrap_or(text)),
            _ => None,
        }
    }

    /// 只持久化重放时有意义的事件；状态 / 连接 / fs 诊断等不记（文件改动另记成 `FileChanged`）。
    pub fn worth_keeping(event: &KernelEvent) -> bool {
        matches!(
            event,
            KernelEvent::AgentMessageChunk { .. }
                | KernelEvent::AgentThoughtChunk { .. }
                | KernelEvent::SteerInjected { .. }
                | KernelEvent::BackgroundResumed { .. }
                | KernelEvent::SubagentResumed { .. }
                | KernelEvent::GoalChanged { .. }
                | KernelEvent::GoalResumed { .. }
                | KernelEvent::GoalEvidenceUpdated { .. }
                | KernelEvent::BackgroundExited { .. }
                | KernelEvent::ToolCallStarted { .. }
                | KernelEvent::ToolCallUpdated { .. }
                | KernelEvent::ToolCallDiff { .. }
                | KernelEvent::ToolCallContent { .. }
                | KernelEvent::SubagentStarted { .. }
                | KernelEvent::SubagentChunk { .. }
                | KernelEvent::SubagentInstruction { .. }
                | KernelEvent::SubagentActivityChanged { .. }
                | KernelEvent::SubagentMessage { .. }
                | KernelEvent::SubagentFinished { .. }
                | KernelEvent::ChildSessionCreated { .. }
                | KernelEvent::ChildSessionPrompted { .. }
                | KernelEvent::ChildSessionClosed { .. }
                | KernelEvent::PlanReplaced { .. }
                | KernelEvent::PermissionAuto { .. }
                | KernelEvent::PermissionRequest { .. }
                | KernelEvent::UserQuestion { .. }
                | KernelEvent::PromptFailed { .. }
                | KernelEvent::Compacting
                | KernelEvent::CompactionUpdated { .. }
                | KernelEvent::Compacted { .. }
                | KernelEvent::CompactFailed { .. }
                | KernelEvent::TurnEnded { .. }
                | KernelEvent::TitleGenerated { .. }
        )
    }
}

/// 读一个日志文件的全部记录；末尾半行（写到一半崩溃）及无法解析的行跳过。
pub fn read_log(path: &Path) -> io::Result<Vec<Record>> {
    Ok(iter_log(path)?.collect())
}

pub(crate) fn iter_log(path: &Path) -> io::Result<impl Iterator<Item = Record>> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut line = String::new();
    Ok(std::iter::from_fn(move || {
        loop {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 {
                return None;
            }
            if let Ok(record) = serde_json::from_str(&line) {
                return Some(record);
            }
        }
    })
    .fuse())
}

/// 会话存储目录。
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    /// 默认位置：`CLAUDESKTOP_DATA_DIR`，否则 Windows `%APPDATA%\claudesktop`，
    /// 其他平台 `$XDG_DATA_HOME/claudesktop` 或 `~/.local/share/claudesktop`。
    pub fn open_default() -> io::Result<Self> {
        Self::open(default_data_dir()?.join("sessions"))
    }

    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 对话窗口上次打开的会话 ID。旧数据目录没有这份记录。
    pub fn last_opened_id(&self, kind: SessionKind) -> Option<String> {
        let id = fs::read_to_string(self.last_opened_path(kind)).ok()?;
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_owned())
    }

    /// 按空间独立更新，避免两个窗口分别切换代码与聊天时覆盖彼此的记录。
    pub fn save_last_opened_id(&self, kind: SessionKind, id: &str) -> io::Result<()> {
        let path = self.last_opened_path(kind);
        let tmp = path.with_extension(new_id(now_ms()));
        let result = fs::write(&tmp, id).and_then(|()| fs::rename(&tmp, &path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    fn last_opened_path(&self, kind: SessionKind) -> PathBuf {
        self.dir.join(match kind {
            SessionKind::Code => "last-opened-code",
            SessionKind::Chat => "last-opened-chat",
        })
    }

    /// 所有会话的元信息，最近更新的在前；损坏的文件跳过。
    pub fn list(&self) -> Vec<SessionMeta> {
        let mut metas: Vec<SessionMeta> = fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| serde_json::from_slice(&fs::read(e.path()).ok()?).ok())
            .collect();
        metas.sort_by_key(|m| std::cmp::Reverse(m.updated_ms));
        metas
    }

    /// 新建会话：生成 ID、写元信息，返回可追加的日志。
    pub fn create(
        &self,
        title: &str,
        cwd: PathBuf,
        agent: &str,
    ) -> io::Result<(SessionMeta, SessionLog)> {
        let now = now_ms();
        let meta = SessionMeta {
            id: new_id(now),
            title: title.to_string(),
            cwd,
            agent: agent.to_string(),
            kernel_session_id: None,
            kernel_sessions: Vec::new(),
            created_ms: now,
            updated_ms: now,
            archived: false,
            task: false,
            worktree: None,
            kind: SessionKind::Code,
            web: None,
            mode: None,
            queued: Vec::new(),
            origin: None,
        };
        self.save_meta(&meta)?;
        let log = self.append_log(&meta.id)?;
        Ok((meta, log))
    }

    /// 覆写元信息（原子：临时文件 + 改名）。
    pub fn save_meta(&self, meta: &SessionMeta) -> io::Result<()> {
        let path = self.meta_path(&meta.id);
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(meta)?)?;
        fs::rename(&tmp, &path)
    }

    /// 打开已有会话的日志用于继续追加。
    pub fn append_log(&self, id: &str) -> io::Result<SessionLog> {
        let file = OpenOptions::new().create(true).append(true).open(self.log_path(id))?;
        Ok(SessionLog { file, pending: None })
    }

    /// 读出全部记录；末尾半行（写到一半崩溃）及无法解析的行跳过。
    pub fn load(&self, id: &str) -> io::Result<Vec<Record>> {
        read_log(&self.log_path(id))
    }

    pub fn delete(&self, id: &str) -> io::Result<()> {
        let _ = fs::remove_file(self.log_path(id));
        // 图片附件、检查点目录一并清掉（没有时目录不存在，忽略）
        let _ = fs::remove_dir_all(self.assets_dir(id));
        let _ = fs::remove_dir_all(self.checkpoints_dir(id));
        fs::remove_file(self.meta_path(id))
    }

    /// 清掉启动时留下的 0 字节孤儿档：没有排队消息、没有 worktree，日志文件不存在或为空。
    /// 只看 `fs::metadata` 的长度，不读日志内容（启动路径不加首帧开销）。
    /// 有图片附件的会话一定有用户消息，日志不会是 0 字节。
    pub fn prune_empty_orphans(&self) -> usize {
        let mut removed = 0;
        for meta in self.list() {
            if !meta.queued.is_empty() || meta.worktree.is_some() {
                continue;
            }
            let empty = fs::metadata(self.log_path(&meta.id)).map(|m| m.len() == 0).unwrap_or(true);
            if empty && self.delete(&meta.id).is_ok() {
                removed += 1;
            }
        }
        removed
    }

    /// 会话的图片附件目录：`<dir>/<id>.assets/`
    fn assets_dir(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.assets"))
    }

    /// 保存一张图片附件（`ext` 为扩展名，如 `png`），返回文件绝对路径。
    pub fn save_image(&self, id: &str, ext: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        let dir = self.assets_dir(id);
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.{ext}", new_id(now_ms())));
        fs::write(&path, bytes)?;
        Ok(path)
    }

    /// 会话的检查点目录：`<dir>/<id>.checkpoints/<sha256>`，文件内容按哈希存一份
    fn checkpoints_dir(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.checkpoints"))
    }

    /// 存一份文件内容（同样的内容只存一次），返回它的哈希。
    pub fn save_blob(&self, id: &str, text: &str) -> io::Result<String> {
        let hash = crate::checkpoint::content_hash(text);
        let dir = self.checkpoints_dir(id);
        let path = dir.join(&hash);
        if !path.exists() {
            fs::create_dir_all(&dir)?;
            let tmp = dir.join(format!("{hash}.tmp"));
            fs::write(&tmp, text)?;
            fs::rename(&tmp, &path)?;
        }
        Ok(hash)
    }

    /// 取回 [`SessionStore::save_blob`] 存的内容。
    pub fn load_blob(&self, id: &str, hash: &str) -> io::Result<String> {
        fs::read_to_string(self.checkpoints_dir(id).join(hash))
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// 会话的追加式日志路径；用量增量索引按字节偏移读取它。
    pub fn log_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }
}

/// 一个会话的追加式日志。连续的同类文本块先合并在内存里，
/// 遇到其他记录、超过 [`COALESCE_LIMIT`] 或 drop 时落盘。
pub struct SessionLog {
    file: File,
    pending: Option<KernelEvent>,
}

impl SessionLog {
    pub fn append(&mut self, record: Record) -> io::Result<()> {
        if let Record::Event { event } = &record {
            if let Some(merged) = self.try_merge(event) {
                if merged >= COALESCE_LIMIT {
                    self.flush()?;
                }
                return Ok(());
            }
            if is_chunk(event) {
                self.flush()?;
                self.pending = Some(event.clone());
                return Ok(());
            }
        }
        self.flush()?;
        self.write_line(&record)
    }

    /// 把合并中的文本块写出去。
    pub fn flush(&mut self) -> io::Result<()> {
        if let Some(event) = self.pending.take() {
            self.write_line(&Record::Event { event })?;
        }
        Ok(())
    }

    /// 与合并中的块同类则并入，返回合并后长度。
    fn try_merge(&mut self, event: &KernelEvent) -> Option<usize> {
        use KernelEvent::{
            AgentMessageChunk as M, AgentThoughtChunk as T, SubagentChunk as S,
            SubagentMessage as D,
        };
        match (self.pending.as_mut()?, event) {
            (M { text: buf }, M { text }) | (T { text: buf }, T { text }) => {
                buf.push_str(text);
                Some(buf.len())
            }
            // 子任务的块：同一个子任务、同是回复或同是思考才并
            (S { task: a, text: buf, thought: x }, S { task: b, text, thought: y })
                if a == b && x == y =>
            {
                buf.push_str(text);
                Some(buf.len())
            }
            (
                D { task: a, message: i, from_parent: x, text: buf, .. },
                D { task: b, message: j, from_parent: y, text, append: true },
            ) if a == b && i == j && x == y => {
                buf.push_str(text);
                Some(buf.len())
            }
            _ => None,
        }
    }

    fn write_line(&mut self, record: &Record) -> io::Result<()> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        // 一次 write 写整行，崩溃时最多丢最后半行（load 会跳过）
        self.file.write_all(&line)
    }
}

impl Drop for SessionLog {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// 折算回退并复制有效记录。可借用时用 [`iter_effective`]，已有所有权时用 [`into_effective`]。
pub fn effective(records: &[Record]) -> Vec<Record> {
    iter_effective(records).cloned().collect()
}

/// 按原顺序借用折算回退后的记录，保留有效的回退备注。
pub fn iter_effective(records: &[Record]) -> impl Iterator<Item = &Record> {
    effective_ranges(records).into_iter().flat_map(|range| &records[range])
}

/// 在原有缓冲里保留有效记录，移动正文、工具结果和附件路径。
pub fn into_effective(mut records: Vec<Record>) -> Vec<Record> {
    let mut ranges = effective_ranges(&records).into_iter();
    let mut range = ranges.next().unwrap();
    if range == (0..records.len()) {
        return records;
    }
    let mut index = 0;
    records.retain(|_| {
        if index == range.end {
            range = ranges.next().unwrap();
        }
        let keep = range.contains(&index);
        index += 1;
        keep
    });
    records
}

/// 从已折算回退的有效记录里截出前 `turn_count` 轮（包含第 `turn_count` 轮的完整回复）。
pub fn prefix_turns(records: &[Record], turn_count: usize) -> &[Record] {
    match records.iter().enumerate().filter(|(_, r)| r.starts_turn()).nth(turn_count) {
        Some((cut, _)) => &records[..cut],
        None => records,
    }
}

pub(crate) enum RewindTarget {
    Ordinary(usize),
    Message(usize),
}

/// 按正文顺序跟踪用户消息，同时保留旧回退所需的普通发送序号。
#[derive(Default)]
pub(crate) struct UserMessages<T> {
    entries: Vec<T>,
    ordinary: Vec<usize>,
}

impl<T> UserMessages<T> {
    pub(crate) fn entries(&self) -> &[T] {
        &self.entries
    }

    pub(crate) fn push(&mut self, record: &Record, entry: T) {
        if matches!(record, Record::User { .. }) {
            self.ordinary.push(self.entries.len());
        }
        self.entries.push(entry);
    }

    /// 丢掉目标消息及其之后的消息，返回目标对应的条目。
    pub(crate) fn rewind(&mut self, target: RewindTarget) -> Option<T> {
        let cut = match target {
            RewindTarget::Ordinary(turn) => *self.ordinary.get(turn)?,
            RewindTarget::Message(turn) => turn,
        };
        if cut >= self.entries.len() {
            return None;
        }
        self.ordinary.truncate(self.ordinary.partition_point(|&index| index < cut));
        self.entries.truncate(cut + 1);
        self.entries.pop()
    }
}

fn effective_ranges(records: &[Record]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut turns = UserMessages::default();
    let mut start = 0;
    for (index, record) in records.iter().enumerate() {
        if record.user_message().is_some() {
            turns.push(record, index);
        } else if let Some(cut) = record.rewind_target().and_then(|target| turns.rewind(target)) {
            ranges.truncate(ranges.partition_point(|range| range.start < cut));
            if let Some(last) = ranges.last_mut() {
                last.end = last.end.min(cut);
            }
            if start < cut {
                ranges.push(start..cut);
            }
            start = index;
        }
    }
    ranges.push(start..records.len());
    ranges
}

fn is_chunk(event: &KernelEvent) -> bool {
    matches!(
        event,
        KernelEvent::AgentMessageChunk { .. }
            | KernelEvent::AgentThoughtChunk { .. }
            | KernelEvent::SubagentChunk { .. }
            | KernelEvent::SubagentMessage { .. }
    )
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// 时间戳 + 进程号 + 计数器：同一进程内单调、跨进程不撞。
fn new_id(now: u64) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{now:011x}-{:x}-{n}", std::process::id())
}

/// 用户数据根目录（会话、权限规则等都放在这里）：`CLAUDESKTOP_DATA_DIR`，否则
/// Windows `%APPDATA%\claudesktop`，其他平台 XDG 数据目录。
pub fn default_data_dir() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDESKTOP_DATA_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    };
    base.map(|b| b.join("claudesktop"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "找不到用户数据目录"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> SessionStore {
        let dir = std::env::temp_dir().join(format!("claudesktop-test-{name}-{}", now_ms()));
        let _ = fs::remove_dir_all(&dir);
        SessionStore::open(dir).unwrap()
    }

    fn chunk(text: &str) -> Record {
        Record::Event { event: KernelEvent::AgentMessageChunk { text: text.into() } }
    }

    #[test]
    fn last_opened_ids_survive_reopening_and_are_independent_by_kind() {
        let store = temp_store("last-opened");
        assert_eq!(store.last_opened_id(SessionKind::Code), None);
        store.save_last_opened_id(SessionKind::Code, "first-code").unwrap();
        store.save_last_opened_id(SessionKind::Chat, "last-chat").unwrap();
        store.save_last_opened_id(SessionKind::Code, "last-code").unwrap();

        let reopened = SessionStore::open(store.dir()).unwrap();
        assert_eq!(reopened.last_opened_id(SessionKind::Code).as_deref(), Some("last-code"));
        assert_eq!(reopened.last_opened_id(SessionKind::Chat).as_deref(), Some("last-chat"));
        assert!(reopened.list().is_empty());
    }

    #[test]
    fn prune_empty_orphans_keeps_sessions_with_content() {
        let store = temp_store("prune");
        // 0 字节孤儿：建了元信息和日志，一条没写
        let (orphan, log) = store.create("空会话", ".".into(), "builtin:test").unwrap();
        drop(log);
        // 日志文件已经没了的孤儿：同样清掉
        let (lost, log) = store.create("丢日志", ".".into(), "builtin:test").unwrap();
        drop(log);
        fs::remove_file(store.log_path(&lost.id)).unwrap();
        // 有内容的：留着
        let (kept, mut log) = store.create("有内容", ".".into(), "builtin:test").unwrap();
        log.append(chunk("你好")).unwrap();
        drop(log);
        // 有排队消息的 0 字节日志：那是用户的待办，留着
        let (queued, log) = store.create("排队", ".".into(), "builtin:test").unwrap();
        drop(log);
        let mut queued_meta = queued.clone();
        queued_meta.queued =
            vec![QueuedPromptMeta { text: "待发".into(), images: Vec::new(), files: Vec::new() }];
        store.save_meta(&queued_meta).unwrap();
        // 有 worktree 的：留着（目录里还有东西）
        let (worktree, log) = store.create("worktree", ".".into(), "builtin:test").unwrap();
        drop(log);
        let mut worktree_meta = worktree.clone();
        worktree_meta.worktree = Some(WorktreeMeta {
            repo: ".".into(),
            branch: "claudesktop/1".into(),
            base: "main".into(),
        });
        store.save_meta(&worktree_meta).unwrap();

        assert_eq!(store.prune_empty_orphans(), 2);
        let ids: Vec<String> = store.list().into_iter().map(|meta| meta.id).collect();
        assert!(!ids.contains(&orphan.id), "0 字节孤儿该清掉");
        assert!(!ids.contains(&lost.id), "日志丢了的孤儿该清掉");
        assert!(ids.contains(&kept.id));
        assert!(ids.contains(&queued.id));
        assert!(ids.contains(&worktree.id));
        // 幂等：再跑一遍没有可清的了
        assert_eq!(store.prune_empty_orphans(), 0);
    }

    #[test]
    fn kind_round_trips_and_old_metas_read_as_code() {
        // 老元信息没有 kind：读成 Code
        let old = r#"{"id":"s","title":"t","cwd":".","agent":"a","created_ms":1,"updated_ms":2}"#;
        let meta: SessionMeta = serde_json::from_str(old).unwrap();
        assert_eq!(meta.kind, SessionKind::Code);
        // Code 会话不写这一项（旧版本读新文件也不受影响），聊天写 "chat"
        assert!(!serde_json::to_string(&meta).unwrap().contains("kind"));
        let mut chat = meta.clone();
        chat.kind = SessionKind::Chat;
        let text = serde_json::to_string(&chat).unwrap();
        assert!(text.contains("\"kind\":\"chat\""), "{text}");
        assert_eq!(serde_json::from_str::<SessionMeta>(&text).unwrap(), chat);
    }

    #[test]
    fn session_origin_round_trips_and_old_metas_read_as_plain() {
        // 老元信息没有 origin：读成普通用户会话
        let old = r#"{"id":"s","title":"t","cwd":".","agent":"a","created_ms":1,"updated_ms":2}"#;
        let meta: SessionMeta = serde_json::from_str(old).unwrap();
        assert!(meta.origin.is_none());
        let mut child = meta.clone();
        child.origin = Some(SessionOrigin {
            parent_id: "p".into(),
            role: "explore".into(),
            call_id: "c1".into(),
            managed: true,
        });
        let text = serde_json::to_string(&child).unwrap();
        assert!(text.contains("\"origin\""), "{text}");
        assert_eq!(serde_json::from_str::<SessionMeta>(&text).unwrap(), child);
        // managed 缺省为 true：手改 / 旧写法都按只读处理
        let bare = r#"{"parent_id":"p","call_id":"c1"}"#;
        let origin: SessionOrigin = serde_json::from_str(bare).unwrap();
        assert!(origin.managed);
        assert!(origin.role.is_empty());
    }

    #[test]
    fn child_session_events_are_worth_keeping() {
        let created = KernelEvent::ChildSessionCreated {
            worktree: None,
            child_session_id: "s/c1".into(),
            call_id: "c1".into(),
            title: "查一下".into(),
            agent: "explore".into(),
            prompt: "找找".into(),
            cwd: ".".into(),
            model: "m".into(),
            async_run: true,
        };
        assert!(Record::worth_keeping(&created));
        assert!(Record::worth_keeping(&KernelEvent::ChildSessionPrompted {
            child_session_id: "s/c1".into(),
            prompt: "再看".into(),
            model: String::new(),
        }));
        assert!(Record::worth_keeping(&KernelEvent::ChildSessionClosed {
            child_session_id: "s/c1".into(),
            call_id: "c1".into(),
            outcome: crate::SubagentOutcome::Completed,
            reason: "end_turn".into(),
            report: None,
            input_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
        }));
    }

    #[test]
    fn queued_prompts_round_trip_and_old_metas_read_empty() {
        // 老元信息没有 queued：读成空队列，写回去也不多写这一项
        let old = r#"{"id":"s","title":"t","cwd":".","agent":"a","created_ms":1,"updated_ms":2}"#;
        let meta: SessionMeta = serde_json::from_str(old).unwrap();
        assert!(meta.queued.is_empty());
        assert!(!serde_json::to_string(&meta).unwrap().contains("\"queued\""));
        let store = temp_store("queued");
        let (mut meta, log) = store.create("t", ".".into(), "builtin:test").unwrap();
        drop(log);
        meta.queued = vec![QueuedPromptMeta {
            text: "还没发出去的一句话".into(),
            images: vec![QueuedImageMeta {
                name: "shot.png".into(),
                media_type: "image/png".into(),
                data: "aGVsbG8=".into(),
            }],
            files: vec![crate::attach::TextAttachment {
                name: "a.txt".into(),
                path: "C:/a.txt".into(),
                text: "内容".into(),
            }],
        }];
        store.save_meta(&meta).unwrap();
        assert_eq!(store.list().pop().unwrap().queued, meta.queued);
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn permission_mode_round_trips_and_old_metas_still_load() {
        let old = r#"{"id":"s","title":"t","cwd":".","agent":"a","created_ms":1,"updated_ms":2}"#;
        let meta: SessionMeta = serde_json::from_str(old).unwrap();
        assert_eq!(meta.mode, None);
        assert!(!serde_json::to_string(&meta).unwrap().contains("\"mode\""));
        let store = temp_store("permission-mode");
        let (mut meta, log) = store.create("t", ".".into(), "builtin:test").unwrap();
        drop(log);
        let updated_ms = meta.updated_ms;
        for mode in ["auto", "default", "plan", "agent-mode"] {
            meta.mode = Some(mode.into());
            store.save_meta(&meta).unwrap();
            let restored = store.list().pop().unwrap();
            assert_eq!(restored.mode.as_deref(), Some(mode));
            assert_eq!(restored.updated_ms, updated_ms);
        }
        fs::remove_dir_all(store.dir()).unwrap();
    }

    #[test]
    fn archived_flag_round_trips_and_old_metas_still_load() {
        // 老的元信息文件没有 archived / task：读成没归档、不是任务
        let old = r#"{"id":"s","title":"t","cwd":".","agent":"a","created_ms":1,"updated_ms":2}"#;
        let meta: SessionMeta = serde_json::from_str(old).unwrap();
        assert!(!meta.archived);
        assert!(!meta.task);
        // 没归档 / 不是任务就不写这两个字段，旧版本读新文件也不受影响
        assert!(!serde_json::to_string(&meta).unwrap().contains("archived"));
        let store = temp_store("archive");
        let (mut meta, _log) = store.create("t", ".".into(), "a").unwrap();
        meta.archived = true;
        meta.task = true;
        store.save_meta(&meta).unwrap();
        assert!(store.list().iter().any(|m| m.id == meta.id && m.archived && m.task));
    }

    #[test]
    fn subagent_chunks_coalesce_per_task_and_kind() {
        let store = temp_store("subagent-chunks");
        let (meta, mut log) = store.create("t", ".".into(), "mock").unwrap();
        let sub = |task: &str, text: &str, thought: bool| Record::Event {
            event: KernelEvent::SubagentChunk { task: task.into(), text: text.into(), thought },
        };
        for record in [
            sub("t1", "想", true),
            sub("t1", "想", true),
            sub("t1", "答", false),
            sub("t2", "另一个", false),
            sub("t1", "案", false),
        ] {
            log.append(record).unwrap();
        }
        drop(log);
        assert_eq!(
            store.load(&meta.id).unwrap(),
            vec![
                sub("t1", "想想", true),
                sub("t1", "答", false),
                sub("t2", "另一个", false),
                sub("t1", "案", false),
            ]
        );
    }

    #[test]
    fn folds_repeated_rewinds_without_copying_surviving_records() {
        let rewind = |turn, conversation| Record::Rewind {
            turn,
            conversation,
            files: 0,
            prompt: format!("回退到 {turn}"),
        };
        let image = Record::User {
            text: "看图".into(),
            images: vec!["saved.png".into()],
            sent: Some("看上传的图片".into()),
        };
        let records = vec![
            chunk("开始"),
            image,
            Record::user("第二轮"),
            Record::user("第三轮"),
            rewind(2, true),
            Record::user("第三轮再问"),
            rewind(1, true),
            Record::user("第二轮再问"),
            rewind(0, false),
            rewind(9, true),
        ];
        let keep = [0, 1, 6, 7, 8, 9];
        let borrowed: Vec<_> = iter_effective(&records).collect();
        for (&index, record) in keep.iter().zip(&borrowed) {
            assert!(std::ptr::eq(&records[index], *record));
        }
        assert_eq!(borrowed.len(), keep.len());
        let expected: Vec<_> = borrowed.into_iter().cloned().collect();
        let Record::User { images, .. } = &records[1] else { unreachable!() };
        let image_ptr = images[0].as_ptr();
        let records = into_effective(records);
        assert_eq!(records, expected);
        let Record::User { images, .. } = &records[1] else { unreachable!() };
        assert_eq!(images[0].as_ptr(), image_ptr);
    }

    #[test]
    fn folds_legacy_and_message_rewinds_with_steers() {
        let steer =
            |text: &str| Record::Event { event: KernelEvent::SteerInjected { text: text.into() } };
        let legacy: Record = serde_json::from_str(
            r#"{"t":"rewind","turn":1,"conversation":true,"files":0,"prompt":"旧第二问"}"#,
        )
        .unwrap();
        let rewind = |turn, conversation| Record::RewindMessage {
            turn,
            conversation,
            files: 0,
            prompt: "插话".into(),
        };
        let mut records = vec![
            Record::user("第一问"),
            chunk("保留的回答"),
            steer("第一处插话"),
            chunk("保留的插话回复"),
            Record::user("旧第二问"),
            steer("旧第二处插话"),
            legacy,
            Record::user("新第二问"),
            steer("新第二处插话"),
            chunk("撤回的回答"),
            rewind(3, false),
            rewind(3, true),
        ];
        let expected = [0, 1, 2, 3, 6, 7, 11].map(|index| &records[index]);
        assert_eq!(iter_effective(&records).collect::<Vec<_>>(), expected);
        let folded = into_effective(records.clone());
        assert_eq!(iter_effective(&folded).collect::<Vec<_>>(), expected);

        // 再切到更早的插话时，中间几次回退的备注也一起丢掉。
        records.push(rewind(1, true));
        records.push(Record::user("换个问法"));
        let legacy_after =
            Record::Rewind { turn: 1, conversation: true, files: 0, prompt: "换个问法".into() };
        records.push(legacy_after.clone());
        let folded = into_effective(records);
        assert_eq!(
            folded,
            [Record::user("第一问"), chunk("保留的回答"), rewind(1, true), legacy_after]
        );
        assert_eq!(into_effective(folded.clone()), folded);
    }

    #[test]
    fn roundtrip_and_coalesce() {
        let store = temp_store("roundtrip");
        let (meta, mut log) = store.create("标题", "C:/proj".into(), "mock").unwrap();
        log.append(Record::user("你好")).unwrap();
        for piece in ["你", "好", "！"] {
            log.append(chunk(piece)).unwrap();
        }
        log.append(Record::Event { event: KernelEvent::AgentThoughtChunk { text: "想".into() } })
            .unwrap();
        log.append(Record::Event {
            event: KernelEvent::TurnEnded { stop_reason: "end_turn".into() },
        })
        .unwrap();
        drop(log);

        let records = store.load(&meta.id).unwrap();
        assert_eq!(
            records,
            vec![
                Record::user("你好"),
                chunk("你好！"),
                Record::Event { event: KernelEvent::AgentThoughtChunk { text: "想".into() } },
                Record::Event { event: KernelEvent::TurnEnded { stop_reason: "end_turn".into() } },
            ]
        );
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn list_sorted_and_tolerates_garbage() {
        let store = temp_store("list");
        let (mut a, _) = store.create("a", "C:/a".into(), "mock").unwrap();
        let (b, _) = store.create("b", "C:/b".into(), "mock").unwrap();
        a.updated_ms = b.updated_ms + 10;
        a.title = "a2".into();
        store.save_meta(&a).unwrap();
        fs::write(store.dir().join("broken.json"), b"{not json").unwrap();
        // 末尾半行：应被跳过而不是让整个会话读不出来
        let mut log = store.append_log(&b.id).unwrap();
        log.append(Record::user("x")).unwrap();
        drop(log);
        OpenOptions::new()
            .append(true)
            .open(store.dir().join(format!("{}.jsonl", b.id)))
            .unwrap()
            .write_all(b"{\"t\":\"user\",\"te")
            .unwrap();

        let titles: Vec<_> = store.list().into_iter().map(|m| m.title).collect();
        assert_eq!(titles, vec!["a2", "b"]);
        assert_eq!(store.load(&b.id).unwrap().len(), 1);
        // 统计记录可以往返
        let turn = Record::Turn {
            at_ms: 5,
            model: None,
            input_tokens: 1,
            output_tokens: 2,
            elapsed_ms: None,
            context_tokens: None,
            forked: false,
        };
        let line = serde_json::to_string(&turn).unwrap();
        assert_eq!(line, r#"{"t":"turn","at_ms":5,"input_tokens":1,"output_tokens":2}"#);
        assert_eq!(serde_json::from_str::<Record>(&line).unwrap(), turn);
        let timed = Record::Turn {
            at_ms: 5,
            model: None,
            input_tokens: 1,
            output_tokens: 2,
            elapsed_ms: Some(1500),
            context_tokens: Some(3),
            forked: false,
        };
        let line = serde_json::to_string(&timed).unwrap();
        assert!(line.ends_with(r#""elapsed_ms":1500,"context_tokens":3}"#));
        assert_eq!(serde_json::from_str::<Record>(&line).unwrap(), timed);
        let forked = Record::Turn {
            at_ms: 5,
            model: None,
            input_tokens: 1,
            output_tokens: 2,
            elapsed_ms: None,
            context_tokens: None,
            forked: true,
        };
        let line = serde_json::to_string(&forked).unwrap();
        assert!(line.ends_with(r#""forked":true}"#));
        assert_eq!(serde_json::from_str::<Record>(&line).unwrap(), forked);
        let legacy_turn = r#"{"t":"turn","at_ms":5,"input_tokens":1,"output_tokens":2}"#;
        assert_eq!(serde_json::from_str::<Record>(legacy_turn).unwrap(), turn);
        let thought = Record::Thought { elapsed_ms: 1200 };
        let line = serde_json::to_string(&thought).unwrap();
        assert_eq!(line, r#"{"t":"thought","elapsed_ms":1200}"#);
        assert_eq!(serde_json::from_str::<Record>(&line).unwrap(), thought);

        store.delete(&a.id).unwrap();
        assert_eq!(store.list().len(), 1);
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn only_conversation_events_are_kept() {
        assert!(Record::worth_keeping(&KernelEvent::TurnEnded { stop_reason: "end_turn".into() }));
        assert!(Record::worth_keeping(&KernelEvent::ToolCallDiff {
            id: "t1".into(),
            diff: crate::DiffView::compute("a.rs", Some("old"), "new"),
        }));
        assert!(!Record::worth_keeping(&KernelEvent::Status("x".into())));
        assert!(!Record::worth_keeping(&KernelEvent::FsRead { path: "a".into(), ok: true }));
    }

    #[test]
    fn saves_images_and_parses_legacy_user_records() {
        let store = temp_store("images");
        let (meta, _) = store.create("图", "C:/x".into(), "mock").unwrap();
        let path = store.save_image(&meta.id, "png", b"png-bytes").unwrap();
        assert!(path.is_absolute());
        assert!(path.to_string_lossy().ends_with(".png"));
        // 旧日志没有 images 字段：能解析，默认为空
        let legacy = r#"{"t":"user","text":"旧记录"}"#;
        assert_eq!(serde_json::from_str::<Record>(legacy).unwrap(), Record::user("旧记录"));
        // 新记录带附件路径，可往返
        let record = Record::User {
            text: "看图".into(),
            images: vec![path.to_string_lossy().into_owned()],
            sent: None,
        };
        let line = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&line).unwrap(), record);
        // 展开过的命令：两样都存，重建上下文用发出去的全文；没展开过不写 sent 键
        let command = Record::User {
            text: "/review a.rs".into(),
            images: Vec::new(),
            sent: Some("请审查 a.rs".into()),
        };
        let line = serde_json::to_string(&command).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&line).unwrap().sent_text(), Some("请审查 a.rs"));
        assert!(!serde_json::to_string(&Record::user("x")).unwrap().contains("sent"));
        assert_eq!(Record::user("x").sent_text(), Some("x"));
        // 没有附件时不写 images 键（日志不膨胀）
        let plain = serde_json::to_string(&Record::user("纯文本")).unwrap();
        assert!(!plain.contains("images"));
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn prefix_turns_slices_at_turn_boundaries() {
        let reply = |text: &str| Record::Event {
            event: KernelEvent::AgentMessageChunk { text: text.into() },
        };
        let steer =
            |text: &str| Record::Event { event: KernelEvent::SteerInjected { text: text.into() } };
        let bg = Record::Event {
            event: KernelEvent::BackgroundResumed {
                id: "bg1".into(),
                command: "echo ok".into(),
                exit_code: Some(0),
                duration_secs: 1,
                context: "bg".into(),
            },
        };
        let sub = Record::Event {
            event: KernelEvent::SubagentResumed { count: 1, context: "sub".into() },
        };
        let goal = Record::Event { event: KernelEvent::GoalResumed { context: "goal".into() } };
        let records = vec![
            Record::user("一"),
            reply("答一"),
            steer("插话"),
            reply("答二"),
            bg.clone(),
            reply("答三"),
            sub.clone(),
            reply("答四"),
            goal.clone(),
            reply("答五"),
        ];
        assert!(prefix_turns(&records, 0).is_empty());
        assert_eq!(prefix_turns(&records, 1), &records[..2]);
        assert_eq!(prefix_turns(&records, 2), &records[..4]);
        assert_eq!(prefix_turns(&records, 3), &records[..6]);
        assert_eq!(prefix_turns(&records, 4), &records[..8]);
        assert_eq!(prefix_turns(&records, 5), &records[..]);
        assert_eq!(prefix_turns(&records, 99), &records[..]);
    }
}
