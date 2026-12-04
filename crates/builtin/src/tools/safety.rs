//! 工具调用的参数解析与权限判定：Action、危险命令拦截、路径保护。

use super::files::*;
use super::shell::*;
use super::*;

#[derive(Deserialize)]
pub(super) struct PathArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
pub(super) struct WriteArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
pub(super) struct EditArgs {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Deserialize)]
pub(super) struct GlobArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct GrepArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    include: Option<String>,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default)]
    files_only: bool,
}

#[derive(Deserialize)]
pub(super) struct ShellArgs {
    command: String,
    #[serde(default)]
    timeout_secs: Option<u64>,
    on_complete: Option<String>,
}

#[derive(Deserialize)]
struct PluginFileArg {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct PluginManageArgs {
    action: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    files: Vec<PluginFileArg>,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    enable: bool,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    subpath: Option<String>,
    #[serde(default)]
    folder: Option<String>,
}

fn parse_plugin_op(args: &str) -> Result<PluginOp, String> {
    let a: PluginManageArgs = serde_json::from_str(args)
        .map_err(|e| format!("Invalid arguments for {PLUGIN_MANAGE}: {e}"))?;
    let need_name = |field: Option<String>, action: &str| {
        field
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{PLUGIN_MANAGE}: `name` is required for action `{action}`"))
    };
    let clean_opt = |s: Option<String>| s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    match a.action.trim().to_ascii_lowercase().as_str() {
        "list" => Ok(PluginOp::List),
        "reload" => Ok(PluginOp::Reload),
        "create" => {
            let raw_name = need_name(a.name, "create")?;
            let name = claudesktop_core::plugin::validate_plugin_name(&raw_name)?.to_string();
            let mut files = Vec::with_capacity(a.files.len());
            for file in a.files {
                claudesktop_core::plugin::validate_declarative_file_path(&file.path)?;
                files.push(claudesktop_core::plugin::DeclarativeFile {
                    path: file.path,
                    content: file.content,
                });
            }
            Ok(PluginOp::Create {
                name,
                version: clean_opt(a.version),
                description: clean_opt(a.description),
                files,
                overwrite: a.overwrite,
                enable: a.enable,
            })
        }
        "install" => {
            let raw_url =
                a.url.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or_else(|| {
                    format!("{PLUGIN_MANAGE}: `url` is required for action `install`")
                })?;
            let url = claudesktop_core::plugin_git::normalize_url(&raw_url)?;
            let subpath = clean_opt(a.subpath);
            let folder = clean_opt(a.folder).or_else(|| {
                subpath.as_deref().and_then(|sub| {
                    sub.trim_end_matches('/')
                        .rsplit('/')
                        .find(|s| !s.is_empty())
                        .map(str::to_string)
                })
            });
            Ok(PluginOp::Install { url, subpath, folder })
        }
        "update" => Ok(PluginOp::Update { name: need_name(a.name, "update")? }),
        "remove" => Ok(PluginOp::Remove { name: need_name(a.name, "remove")? }),
        "enable" => Ok(PluginOp::Enable { name: need_name(a.name, "enable")? }),
        "disable" => Ok(PluginOp::Disable { name: need_name(a.name, "disable")? }),
        other => Err(format!(
            "{PLUGIN_MANAGE}: unknown action `{other}` (expected list, create, install, update, remove, enable, disable, or reload)"
        )),
    }
}

impl Action {
    /// 工具名 + JSON 参数 → 动作；错误信息直接回给模型。
    pub fn parse(name: &str, arguments: &str, cwd: &Path) -> Result<Self, String> {
        let args = if arguments.trim().is_empty() { "{}" } else { arguments };
        fn de<T: for<'a> Deserialize<'a>>(name: &str, args: &str) -> Result<T, String> {
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments for {name}: {e}"))
        }
        let need_path = |p: Option<String>| {
            p.filter(|p| !p.trim().is_empty())
                .map(|p| resolve(cwd, &p))
                .ok_or_else(|| format!("{name}: `path` is required"))
        };
        Ok(match name {
            READ_FILE => {
                let a: PathArgs = de(name, args)?;
                Self::Read {
                    path: need_path(a.path)?,
                    offset: a.offset.unwrap_or(1).max(1),
                    limit: a.limit.filter(|&l| l > 0).unwrap_or(READ_LIMIT),
                }
            }
            LIST_DIR => {
                let a: PathArgs = de(name, args)?;
                Self::List {
                    path: a
                        .path
                        .filter(|p| !p.trim().is_empty())
                        .map_or_else(|| cwd.to_path_buf(), |p| resolve(cwd, &p)),
                }
            }
            WRITE_FILE => {
                let a: WriteArgs = de(name, args)?;
                Self::Write { path: need_path(Some(a.path))?, content: a.content }
            }
            EDIT_FILE => {
                let a: EditArgs = de(name, args)?;
                Self::Edit {
                    path: need_path(Some(a.path))?,
                    old: a.old_string,
                    new: a.new_string,
                    all: a.replace_all,
                }
            }
            SHELL => {
                let a: ShellArgs = de(name, args)?;
                if a.command.trim().is_empty() {
                    return Err("shell: `command` is empty".into());
                }
                let secs =
                    a.timeout_secs.unwrap_or(SHELL_TIMEOUT_DEFAULT).clamp(1, SHELL_TIMEOUT_MAX);
                Self::Shell {
                    command: a.command,
                    timeout: Duration::from_secs(secs),
                    cwd: cwd.to_path_buf(),
                }
            }
            SHELL_BACKGROUND => {
                let a: ShellArgs = de(name, args)?;
                if a.command.trim().is_empty() {
                    return Err("shell_background: `command` is empty".into());
                }
                Self::ShellBackground {
                    command: a.command,
                    cwd: cwd.to_path_buf(),
                    on_complete: a.on_complete.filter(|s| !s.trim().is_empty()),
                }
            }
            SHELL_FOLLOWUP => {
                #[derive(Deserialize)]
                struct Args {
                    id: String,
                    instruction: String,
                }
                let a: Args = de(name, args)?;
                Self::ShellFollowup { id: a.id, instruction: a.instruction }
            }
            SHELL_OUTPUT => {
                let a: ShellOutputArgs = de(name, args)?;
                let id = a.id.trim();
                if id.is_empty() {
                    return Err("shell_output: `id` is empty".into());
                }
                Self::ShellOutput {
                    id: id.to_string(),
                    wait_secs: a.wait_secs.unwrap_or(5).min(crate::bgtasks::WAIT_MAX_SECS),
                }
            }
            SHELL_STOP => {
                let a: ShellOutputArgs = de(name, args)?;
                let id = a.id.trim();
                if id.is_empty() {
                    return Err("shell_stop: `id` is empty".into());
                }
                Self::ShellStop { id: id.to_string() }
            }
            GLOB => {
                let a: GlobArgs = de(name, args)?;
                if a.pattern.trim().is_empty() {
                    return Err("glob: `pattern` is empty".into());
                }
                globset::Glob::new(a.pattern.trim())
                    .map_err(|e| format!("glob: invalid pattern: {e}"))?;
                Self::Glob {
                    pattern: a.pattern.trim().to_string(),
                    root: dir_or_cwd(cwd, a.path),
                    cwd: cwd.to_path_buf(),
                }
            }
            GREP => {
                let a: GrepArgs = de(name, args)?;
                if a.pattern.is_empty() {
                    return Err("grep: `pattern` is empty".into());
                }
                regex::RegexBuilder::new(&a.pattern)
                    .case_insensitive(a.ignore_case)
                    .build()
                    .map_err(|e| format!("grep: invalid regex: {e}"))?;
                let include = a.include.map(|g| g.trim().to_string()).filter(|g| !g.is_empty());
                if let Some(g) = &include {
                    globset::Glob::new(g)
                        .map_err(|e| format!("grep: invalid include glob: {e}"))?;
                }
                Self::Grep {
                    pattern: a.pattern,
                    root: dir_or_cwd(cwd, a.path),
                    include,
                    ignore_case: a.ignore_case,
                    files_only: a.files_only,
                    cwd: cwd.to_path_buf(),
                }
            }
            WEB_FETCH => {
                let a: FetchArgs = de(name, args)?;
                Self::Fetch {
                    url: crate::fetch::normalize_url(&a.url)?,
                    offset: a.offset.unwrap_or(0),
                    public_only: false,
                }
            }
            WEB_SEARCH => {
                let a: SearchArgs = de(name, args)?;
                Self::Search { query: a.query }
            }
            crate::subagent::TASK => {
                let a: crate::subagent::TaskArgs = de(name, args)?;
                if a.prompt.trim().is_empty() {
                    return Err("task: `prompt` is empty".into());
                }
                Self::Task {
                    description: a.description.trim().to_string(),
                    prompt: a.prompt,
                    agent: a.subagent_type.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()),
                    todo_id: a.todo_id.map(|id| id.trim().to_owned()),
                    isolation: a.isolation,
                }
            }
            crate::subagent::TASK_STATUS => {
                let a: crate::subagent::TaskStatusArgs = de(name, args)?;
                let child = a.child_id.map(|id| id.trim().to_string()).filter(|id| !id.is_empty());
                Self::TaskStatus { child }
            }
            crate::subagent::TASK_SEND => {
                let a: crate::subagent::TaskSendArgs = de(name, args)?;
                if a.child_id.trim().is_empty() {
                    return Err("task_send: `child_id` is required".into());
                }
                if a.prompt.trim().is_empty() {
                    return Err("task_send: `prompt` is empty".into());
                }
                Self::TaskSend { child: a.child_id.trim().to_string(), prompt: a.prompt }
            }
            crate::subagent::TASK_CLOSE => {
                let a: crate::subagent::TaskCloseArgs = de(name, args)?;
                if a.child_id.trim().is_empty() {
                    return Err("task_close: `child_id` is required".into());
                }
                Self::TaskClose { child: a.child_id.trim().to_string() }
            }
            PLUGIN_MANAGE => Self::PluginManage { op: parse_plugin_op(args)? },
            other if is_browser_tool(other) => Self::Browser(parse_browser_action(other, args)?),
            other => return Err(format!("Unknown tool `{other}`")),
        })
    }

    /// 写文件 / 改文件的目标路径（检查点在执行前后各读一次）；其余工具为 None。
    pub fn written_path(&self) -> Option<&Path> {
        match self {
            Self::Write { path, .. } | Self::Edit { path, .. } => Some(path),
            _ => None,
        }
    }

    pub fn access(&self) -> Access {
        match self {
            Self::Task { isolation: Some(_), .. } => Access::Exec,
            // 子任务本身不用授权：它里面的每个调用照常问
            Self::Read { .. }
            | Self::List { .. }
            | Self::Glob { .. }
            | Self::Grep { .. }
            | Self::Task { .. }
            | Self::TaskStatus { .. }
            | Self::TaskSend { .. }
            | Self::TaskClose { .. } => Access::Read,
            // 读后台输出 / 停任务是对已有调用的跟进，不再问
            Self::ShellOutput { .. } | Self::ShellFollowup { .. } | Self::ShellStop { .. } => {
                Access::Read
            }
            Self::Write { .. } | Self::Edit { .. } => Access::Edit,
            Self::Shell { .. } | Self::ShellBackground { .. } => Access::Exec,
            Self::Fetch { .. } | Self::Search { .. } => Access::Fetch,
            Self::Browser(cmd) => {
                if matches!(
                    cmd,
                    claudesktop_core::browser::BrowserCommand::Snapshot
                        | claudesktop_core::browser::BrowserCommand::Screenshot { .. }
                ) {
                    Access::Read
                } else {
                    Access::Browser
                }
            }
            Self::Mcp { read_only, .. } => Access::Mcp { read_only: *read_only },
            Self::PluginManage { op } => match op {
                PluginOp::List | PluginOp::Reload => Access::Read,
                PluginOp::Create { enable: false, .. } => Access::Edit,
                PluginOp::Create { enable: true, .. }
                | PluginOp::Install { .. }
                | PluginOp::Update { .. }
                | PluginOp::Remove { .. }
                | PluginOp::Enable { .. }
                | PluginOp::Disable { .. } => Access::Exec,
            },
        }
    }

    /// ACP 工具种类（UI 据此选图标 / 名称）
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Read { .. } | Self::List { .. } => "read",
            Self::Glob { .. } | Self::Grep { .. } => "search",
            Self::Write { .. } | Self::Edit { .. } => "edit",
            Self::Shell { .. } | Self::ShellBackground { .. } => "execute",
            Self::ShellOutput { .. } | Self::ShellFollowup { .. } | Self::ShellStop { .. } => {
                "read"
            }
            Self::Fetch { .. } | Self::Search { .. } | Self::Browser(..) => "fetch",
            Self::Mcp { .. } => "other",
            Self::Task { .. }
            | Self::TaskStatus { .. }
            | Self::TaskSend { .. }
            | Self::TaskClose { .. } => "think",
            Self::PluginManage { op } => match op {
                PluginOp::List | PluginOp::Reload => "read",
                PluginOp::Create { .. } => "edit",
                PluginOp::Install { .. }
                | PluginOp::Update { .. }
                | PluginOp::Remove { .. }
                | PluginOp::Enable { .. }
                | PluginOp::Disable { .. } => "execute",
            },
        }
    }

    /// UI 工具行标题：`Read src/main.rs`、`` `cargo test` ``
    pub fn title(&self, cwd: &Path) -> String {
        match self {
            Self::Read { path, .. } => format!("Read {}", display(cwd, path)),
            Self::List { path } => format!("List {}", display(cwd, path)),
            Self::Write { path, .. } => format!("Write {}", display(cwd, path)),
            Self::Edit { path, .. } => format!("Edit {}", display(cwd, path)),
            Self::Shell { command, .. } => format!("`{}`", command.trim()),
            Self::ShellBackground { command, .. } => format!("`{}`（后台）", command.trim()),
            Self::ShellOutput { id, .. } => format!("后台输出 {id}"),
            Self::ShellFollowup { id, .. } => format!("修改后台续办 {id}"),
            Self::ShellStop { id } => format!("结束后台任务 {id}"),
            Self::Fetch { url, .. } => format!("Fetch {url}"),
            Self::Search { query } => format!("Search {query}"),
            Self::Browser(cmd) => browser_action_title(cmd),
            Self::TaskStatus { child: Some(child) } => format!("Task status {child}"),
            Self::TaskStatus { child: None } => "Task status".into(),
            Self::TaskSend { child, .. } => format!("Task send {child}"),
            Self::TaskClose { child } => format!("Close {child}"),
            Self::Task { description, isolation: Some(_), .. } => {
                format!("Task {description}（独立 worktree）")
            }
            Self::Task { description, agent, .. } => match agent {
                Some(agent) if agent != crate::subagent::GENERAL => {
                    format!("Task {description}（{agent}）")
                }
                _ => format!("Task {description}"),
            },
            // `github:search_issues {"q":"bug"}`：参数压成一行、截短
            Self::Mcp { server, tool, arguments, .. } => {
                let args = arguments.to_string();
                let args: String = if args.chars().count() > 80 {
                    args.chars().take(80).collect::<String>() + "…"
                } else {
                    args
                };
                format!("{server}:{tool} {args}")
            }
            Self::Glob { pattern, root, cwd } => match display(cwd, root).as_str() {
                "." => format!("Glob {pattern}"),
                dir => format!("Glob {pattern} in {dir}"),
            },
            Self::Grep { pattern, root, include, cwd, .. } => {
                let mut t = format!("Grep {pattern}");
                let dir = display(cwd, root);
                if dir != "." {
                    t.push_str(&format!(" in {dir}"));
                }
                if let Some(g) = include {
                    t.push_str(&format!(" ({g})"));
                }
                t
            }
            Self::PluginManage { op } => plugin_action_title(op, None),
        }
    }

    /// 写类工具的目标是否在工作目录内（工作目录外的写入永远要询问）
    pub fn inside(&self, cwd: &Path) -> bool {
        match self {
            Self::Write { path, .. } | Self::Edit { path, .. } => path.starts_with(normalize(cwd)),
            Self::PluginManage { .. } => false,
            _ => true,
        }
    }

    /// 这次读会不会读到本程序自己的凭据 / 配置（[`is_app_secret_path`]）。
    /// `Read` 看目标文件；`Grep` / `Glob` 看搜索根：根就是数据目录本身（会把
    /// `settings.json` 一起搜出来）或在 `mcp-auth/` 下才算——`sessions/`、`gateway/`
    /// 这些排查日志照旧能读。
    #[cfg(test)]
    pub fn app_secret_target(&self) -> Option<&Path> {
        let data_dir = claudesktop_core::default_data_dir().ok();
        self.app_secret_target_in(data_dir.as_deref())
    }

    pub(crate) fn app_secret_target_in(&self, data_dir: Option<&Path>) -> Option<&Path> {
        // 路径相等也忽略大小写；搜数据目录的更上级目录同样拦（结果会带出凭据文件名）
        let is_data_dir = |path: &Path| {
            data_dir.is_some_and(|d| {
                let (p, d) = (normalize(path), normalize(d));
                starts_with_ignore_case(&p, &d) && starts_with_ignore_case(&d, &p)
            })
        };
        let hit = |path: &Path| is_app_secret_path(path, data_dir) || is_data_dir(path);
        let covers_data_dir = |root: &Path| {
            data_dir.is_some_and(|d| starts_with_ignore_case(&normalize(d), &normalize(root)))
        };
        match self {
            Self::Read { path, .. } if hit(path) => Some(path),
            Self::Grep { root, .. } | Self::Glob { root, .. }
                if hit(root) || covers_data_dir(root) =>
            {
                Some(root)
            }
            _ => None,
        }
    }

    /// 「总是允许」对应的规则；None = 不提供该选项。
    /// - 编辑：`edit`（仅工作目录内）
    /// - shell：`shell:<程序> [子命令]`，含管道 / 重定向 / 串联等的复合命令不提供
    /// - 抓网页：`fetch:<主机名>`
    /// - MCP 工具：`mcp:<服务器>:<工具>`
    pub fn rule(&self, cwd: &Path) -> Option<String> {
        match self {
            Self::Write { .. } | Self::Edit { .. } => self.inside(cwd).then(|| "edit".to_string()),
            Self::Shell { command, .. } | Self::ShellBackground { command, .. } => {
                shell_rule(command).map(|r| format!("shell:{r}"))
            }
            Self::Fetch { url, .. } => Some(format!("fetch:{}", crate::fetch::host_of(url))),
            Self::Search { .. } => Some("search".to_string()),
            Self::Browser(..) => Some("browser".to_string()),
            Self::Mcp { server, tool, .. } => Some(format!("mcp:{server}:{tool}")),
            _ => None,
        }
    }

    /// 写 / 改文件将产生的改动（执行前算，供权限卡片和工具卡片展示）；
    /// 其他工具、预计会失败或文件不适合预览时返回 None。
    pub fn preview_from(&self, cwd: &Path, old_text: Option<&str>) -> Option<DiffView> {
        match self {
            Self::Write { path, content } => {
                Some(DiffView::compute(display(cwd, path), old_text, content))
            }
            Self::Edit { path, old, new, all } => {
                let text = old_text?;
                let r = replace_in(text, path, old, new, *all).ok()?;
                Some(DiffView::compute(display(cwd, path), Some(text), &r.text))
            }
            _ => None,
        }
    }

    /// 这次改动能不能按块同意：写文件 / 改文件且预先算得出 diff 时给出每个文件的块
    /// （块的划分在 `claudesktop_core::hunks_with_context`，和逐块审查、按块写盘同一份）。
    pub fn permission_hunks(&self, cwd: &Path) -> Option<claudesktop_core::PermissionHunks> {
        let old = match self {
            Self::Write { path, .. } | Self::Edit { path, .. } => read_for_preview(path).ok()?,
            _ => return None,
        };
        let new = match self {
            Self::Write { path: _, content } => content.clone(),
            Self::Edit { path, old: from, new, all } => {
                let text = old.as_deref()?;
                replace_in(text, path, from, new, *all).ok()?.text
            }
            _ => return None,
        };
        let hunks = claudesktop_core::hunks_with_context(old.as_deref().unwrap_or(""), &new);
        // 太大的改动（生成的大文件之类）不给按块勾：块要整份进权限事件和会话日志、权限卡每帧都要画，
        // 这时权限卡退回整段放行 / 拒绝（预览走 `DiffView`，有行数上限）
        let lines: usize = hunks.iter().map(|h| h.lines.len()).sum();
        if hunks.is_empty() || lines > PERMISSION_HUNK_MAX_LINES {
            return None;
        }
        let path = self.written_path().map(|p| display(cwd, p)).unwrap_or_default();
        Some(claudesktop_core::PermissionHunks {
            files: vec![claudesktop_core::HunkFile { path, hunks, whole_file: old.is_none() }],
        })
    }

    /// 执行；`should_stop` 用于中断长命令，命令跑着时隔一阵把到目前为止的输出预览交给
    /// `progress`（见 [`claudesktop_core::output_tail_preview`]）。`keep` 给了就只写这些块
    /// （按块部分同意，见 [`claudesktop_core::PartialGrant`]）：其余块保持文件原来的内容。
    /// 只有写文件 / 改文件认它，其它工具忽略。
    pub fn run(
        &self,
        should_stop: &dyn Fn() -> bool,
        progress: &dyn Fn(String),
        keep: Option<&KeepHunks>,
    ) -> ToolOutput {
        match self {
            Self::Read { path, offset, limit } => read_file(path, *offset, *limit),
            Self::List { path } => list_dir(path),
            Self::Write { path, content } => write_file(path, content, keep),
            Self::Edit { path, old, new, all } => edit_file(path, old, new, *all, keep),
            Self::Shell { command, timeout, cwd } => {
                run_shell(command, cwd, *timeout, should_stop, progress)
            }
            Self::ShellBackground { command, cwd, .. } => {
                start_background(command, cwd, None, None, should_stop)
            }
            Self::ShellFollowup { id, instruction } => {
                match crate::bgtasks::update_followup(id, instruction) {
                    Ok(text) => ToolOutput::ok(text, text),
                    Err(e) => ToolOutput::fail(e, "无法更新续办"),
                }
            }
            Self::ShellOutput { id, wait_secs } => {
                match crate::bgtasks::output(id, Duration::from_secs(*wait_secs), should_stop) {
                    Ok(text) => {
                        let summary = crate::bgtasks::clip(
                            text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim(),
                            60,
                        );
                        ToolOutput::ok(clip_output_front(&text), summary)
                    }
                    Err(e) => ToolOutput::fail(e, "没有这个任务"),
                }
            }
            Self::ShellStop { id } => match crate::bgtasks::stop_owned(id) {
                Ok(text) => ToolOutput::ok(text.clone(), text),
                Err(e) => ToolOutput::fail(e, "没有这个任务"),
            },
            Self::Glob { pattern, root, cwd } => glob_files(pattern, root, cwd, should_stop),
            Self::Grep { pattern, root, include, ignore_case, files_only, cwd } => grep_files(
                pattern,
                root,
                include.as_deref(),
                *ignore_case,
                *files_only,
                cwd,
                should_stop,
            ),
            Self::Fetch { url, offset, public_only } => {
                crate::fetch::fetch(url, *offset, *public_only, should_stop)
            }
            Self::Search { query } => crate::websearch::search(query, should_stop),
            Self::Mcp { .. } => {
                ToolOutput::fail("MCP tool was not routed to its server", "内部错误")
            }
            Self::Task { .. }
            | Self::TaskStatus { .. }
            | Self::TaskSend { .. }
            | Self::TaskClose { .. } => {
                ToolOutput::fail("task tool was not routed to a subagent", "内部错误")
            }
            Self::Browser(..) => {
                ToolOutput::fail("browser tool was not routed to the browser driver", "内部错误")
            }
            Self::PluginManage { .. } => ToolOutput::fail(
                "plugin_manage tool was not routed to the plugin engine",
                "内部错误",
            ),
        }
    }
}

/// 硬熔断：即使「自动」模式也不放行的动作，返回原因（英文，直接当拒绝理由给模型）。
///
/// - 删除类命令指向关键路径（文件系统根、盘符根、家目录、工作目录及其父级、顶层目录）：
///   `rm -rf /`、`rm -rf ~`、`rm -rf <工作目录>`、`Remove-Item -Recurse -Force C:\` …
/// - 写信任根与受保护文件（`.gitconfig`、`.git`、`.ssh`、`.claudesktop/`、shell 启动脚本、
///   包管理器配置，以及数据目录里的 `settings.json`、`permissions.json`、各类密钥等）。
///   `plugins/<x>/{skills,commands,agents}/` 走分类器；`plugins/<x>/{hooks,.mcp.json,plugin.json}`
///   与 `mcp.json` 走 [`needs_user_confirm`] 降级弹确认卡，不再硬熔断。
#[cfg(test)]
pub fn hard_block(action: &Action, cwd: &Path) -> Option<String> {
    let data_dir = claudesktop_core::default_data_dir().ok();
    hard_block_in(action, cwd, data_dir.as_deref())
}

pub(crate) fn hard_block_in(
    action: &Action,
    cwd: &Path,
    data_dir: Option<&Path>,
) -> Option<String> {
    // 读本程序自己的凭据 / 配置（`settings.json`、`brave_key`、`mcp-auth/**` …）：
    // 自动模式下不交给分类器，一律拦（否则 API Key 会被抄进对话）
    if let Some(path) = action.app_secret_target_in(data_dir) {
        return Some(format!(
            "Automatic mode never reads this program's own credentials and config (`{}`): they \
             hold API keys and permission rules. Ask the user to look at it themselves, or have \
             them paste only the non-secret part.",
            path.display()
        ));
    }
    match action {
        Action::Shell { command, .. } | Action::ShellBackground { command, .. } => {
            if let Some(target) = secret_read_target_in(command, cwd, data_dir) {
                return Some(format!(
                    "Automatic mode never reads this program's own credentials and config \
                     (`{target}`): they hold API keys and permission rules. Ask the user to look \
                     at it themselves."
                ));
            }
            let target = critical_removal_target(command, cwd)?;
            Some(format!(
                "Automatic mode blocks recursive removal of a critical path (`{target}`): \
                 the filesystem root, a drive root, the home directory, or the working directory \
                 and its parents. Nothing was deleted. Choose a safer approach (a specific \
                 subdirectory, or a branch), or ask the user to run this themselves."
            ))
        }
        Action::Write { path, .. } | Action::Edit { path, .. } => {
            (path_protection(path, data_dir) == PathProtection::HardBlock).then(|| {
                format!(
                    "Automatic mode never writes to protected files such as secrets, shell startup \
                     scripts, package-manager settings and the agent's own config (`{}`). \
                     Ask the user to make this change themselves.",
                    path.display()
                )
            })
        }
        _ => None,
    }
}

/// 自动模式下哪些动作不给分类器自决、也不硬拒绝，而是降级弹出权限确认卡让用户点「允许一次」。
pub(crate) fn needs_user_confirm(action: &Action, data_dir: Option<&Path>) -> bool {
    match action {
        Action::Write { path, .. } | Action::Edit { path, .. } => {
            path_protection(path, data_dir) == PathProtection::Confirm
        }
        Action::PluginManage { op } => op.needs_user_confirm(),
        _ => false,
    }
}

/// 命令里在读本程序自己的凭据文件时返回那个目标。
///
/// 不去猜命令形状（`cat`、`Get-Content`、`[IO.File]::ReadAllText`、`node -e`、
/// `cd …; cat …` 都能读）：先在整条命令里找「按路径段出现的数据目录名 + 凭据文件名」，
/// 再对每个去壳后的 token 展开 `%VAR%` / `$env:VAR` 并逐段比对
/// （[`is_app_secret_path`]）；`sessions/`、`gateway/` 这类排查日志不拦。
#[cfg(test)]
pub(super) fn secret_read_target(command: &str, cwd: &Path) -> Option<String> {
    let data_dir = claudesktop_core::default_data_dir().ok();
    secret_read_target_in(command, cwd, data_dir.as_deref())
}

pub(super) fn secret_read_target_in(
    command: &str,
    cwd: &Path,
    data_dir: Option<&Path>,
) -> Option<String> {
    let data_dir = data_dir?;
    let dir_name = data_dir.file_name().map(|n| n.to_string_lossy().to_lowercase())?;
    let lower = command.to_ascii_lowercase();
    let names_secret = APP_SECRET_FILES
        .iter()
        .chain(APP_SECRET_DIRS.iter())
        .any(|name| lower.contains(&name.to_ascii_lowercase()));
    if !dir_name.is_empty() && contains_path_segment(&lower, &dir_name) && names_secret {
        return Some(command.trim().to_string());
    }
    command
        .split(|c: char| {
            c.is_whitespace()
                || matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '|' | '&')
        })
        .filter(|word| !word.is_empty() && !word.starts_with('-'))
        .find_map(|word| {
            let path =
                expand_env(word).unwrap_or_else(|| resolve(cwd, word.trim_matches(['"', '\''])));
            is_app_secret_path(&path, Some(data_dir)).then(|| path.display().to_string())
        })
}

/// `name` 在命令里是不是当路径段用的：前面是路径分隔符 / 盘符冒号 / 引号或行首，
/// 后面是分隔符 / 空白 / 引号 / 行尾。避免把 `-p claudesktop`、`fix(claudesktop):`
/// 这类项目名当成数据目录。
fn contains_path_segment(lower: &str, name: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        let before_ok =
            start == 0 || matches!(bytes[start - 1], b'/' | b'\\' | b':' | b'"' | b'\'');
        let after_ok = end == bytes.len()
            || bytes[end].is_ascii_whitespace()
            || matches!(bytes[end], b'/' | b'\\' | b';' | b'&' | b'|' | b'"' | b'\'' | b',' | b')');
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

/// 把 `%APPDATA%`、`$env:APPDATA`、`${env:APPDATA}`、`$HOME` 这类前缀展开成真实路径；
/// 认不出环境变量就返回 None（当普通相对路径处理）。
fn expand_env(token: &str) -> Option<std::path::PathBuf> {
    let join = |var: &str, rest: &str| {
        std::env::var_os(var)
            .map(|v| std::path::PathBuf::from(v).join(rest.trim_start_matches(['/', '\\'])))
    };
    if let Some(inner) = token.strip_prefix('%') {
        let (var, rest) = inner.split_once('%')?;
        return join(var, rest);
    }
    if let Some(inner) = token.strip_prefix("${env:").or_else(|| token.strip_prefix("${")) {
        let (var, rest) = inner.split_once('}')?;
        return join(var, rest);
    }
    if let Some(inner) = token.strip_prefix("$env:").or_else(|| token.strip_prefix('$')) {
        let end = inner.find(['/', '\\']).unwrap_or(inner.len());
        return join(&inner[..end], &inner[end..]);
    }
    None
}

/// 明显只读的命令白名单：「自动」模式里命中就直接放行、不调分类器（见 `lib.rs` 的
/// `authorize`）。省掉 `ls`、`git status` 这类命令的一次小模型往返。
///
/// 宁缺毋滥，往保守里判：
/// - 只认**单个**命令——出现任何能拼第二条命令、改输出去向或展开出别的东西的字符就不认：
///   `&`（含 `&&` 和单个 `&`：sh 的后台、cmd 的连接符）、`|`、`;`、换行、重定向、
///   `$`（sh / PowerShell 的变量和命令替换）、反引号、括号（PowerShell 的 `( … )` /
///   `@( … )` 子表达式）、花括号（脚本块）；
/// - 只认白名单里的前缀（第一个词，加上恰好需要的第二个词）；**会跑项目代码的不收**
///   （`cargo build` / `test` / `check` 会跑 build.rs、过程宏和测试，而工作目录内的编辑
///   是免审的，两步一拼就绕过了分类器）；
/// - 白名单内的命令带了会写盘或会跑别的程序的参数也不认（`--output` / `--fix` / `--write`、
///   `rg --pre`、`find -fprint` / `-fls`；前缀匹配会把 `--fix-dry-run` 这类也拦下，
///   多走一次分类器无害）。
///
/// 认不出的后果只是多一次分类器往返，误认的后果是没审就放行。
pub fn reads_only(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    // 任何「不止一条命令 / 输出不落在终端 / 会展开出别的东西」的形状都放弃判定
    if command.contains(['&', '|', ';', '\n', '\r', '>', '<', '$', '`', '(', ')', '{', '}']) {
        return false;
    }
    let words: Vec<&str> = command.split_whitespace().collect();
    // 会写盘 / 会跑别的程序的参数：哪怕命令本身在白名单里也不算只读
    if words[1..]
        .iter()
        .any(|w| w.starts_with("--output") || w.starts_with("--fix") || w.starts_with("--write"))
    {
        return false;
    }
    let second = words.get(1).copied();
    match words[0] {
        "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "grep" | "dir" | "type" => true,
        // --pre 对每个文件跑一个程序（--pre-glob 跟着它走，一并拦）
        "rg" => !words[1..].iter().any(|w| w.starts_with("--pre")),
        // -exec / -execdir / -ok / -okdir 跑命令，-delete 删文件，-fprint* / -fls 写文件
        "find" => !words[1..].iter().any(|w| {
            w.starts_with("-exec")
                || w.starts_with("-ok")
                || w.starts_with("-fprint")
                || matches!(*w, "-delete" | "-fls")
        }),
        "git" => match second {
            Some("status" | "diff" | "log" | "show" | "rev-parse") => true,
            // 只认列分支：带分支名就是新建，-d / -m / -c / -u 这些是删、改名、复制、改上游
            Some("branch") => words[2..].iter().all(|w| {
                matches!(
                    *w,
                    "-a" | "-r"
                        | "-v"
                        | "-vv"
                        | "-l"
                        | "--list"
                        | "--all"
                        | "--remotes"
                        | "--verbose"
                        | "--show-current"
                )
            }),
            _ => false,
        },
        "cargo" => second == Some("metadata"),
        "node" => second == Some("--version"),
        "npm" => second == Some("ls"),
        _ => false,
    }
}

/// 路径写入保护分级：
/// - `None`：普通文件；
/// - `PluginDeclarative`：`plugins/<插件>/{skills,commands,agents}/**`，纯声明式能力文件，
///   在自动模式下放给分类器按用户意图放行；
/// - `Confirm`：可执行插件配置（`hooks/`、`.mcp.json`、`plugin.json`）及全局/项目 MCP 配置，
///   在自动模式下不硬拒绝、也不交给分类器自决，而是降级弹出权限确认卡让用户点「允许一次」；
/// - `HardBlock`：信任根与凭据（`settings.json`、`permissions.json`、各类 key、`.claudesktop/`、
///   `.git/`、`.ssh/`、`.env*`、shell 启动脚本等），在自动模式下永远硬熔断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathProtection {
    None,
    PluginDeclarative,
    Confirm,
    HardBlock,
}

/// 受保护的文件名（写这些一律不放行）：密钥、shell 启动脚本、包管理器 / 钩子配置。
pub(super) const PROTECTED_FILES: [&str; 23] = [
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_aliases",
    ".bash_logout",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".profile",
    ".envrc",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnpmfile.cjs",
    ".pre-commit-config.yaml",
    "lefthook.yml",
    "gradle-wrapper.properties",
    "maven-wrapper.properties",
    ".ripgreprc",
    "pyrightconfig.json",
];

/// 受保护的目录（其中任何文件的写入都不放行）；`.claudesktop` 是项目级配置（含权限规则）
pub(super) const PROTECTED_DIRS: [&str; 5] =
    [".git", ".cargo", ".config/git", ".ssh", ".claudesktop"];

/// 本程序自己的凭据 / 配置文件（数据目录下）：读它们等于把 API Key 抄进对话。
/// 只拦这些，不拦同目录的 `sessions/`、`gateway/` 日志（排查要用），也不拦项目的 `.env`。
const APP_SECRET_FILES: [&str; 5] =
    ["settings.json", "brave_key", "deepseek_key", "mcp.json", "auth.json"];
/// 数据目录下整棵都要拦的子目录（MCP 授权令牌）
const APP_SECRET_DIRS: [&str; 1] = ["mcp-auth"];

fn lower_components(path: &Path) -> Vec<String> {
    path.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
}

/// 这个路径是不是本程序的凭据文件：在数据目录下，且是 [`APP_SECRET_FILES`] 之一
/// 或位于 [`APP_SECRET_DIRS`] 之下。
pub(crate) fn is_app_secret_path(path: &Path, data_dir: Option<&Path>) -> bool {
    let Some(dir) = data_dir else { return false };
    // 逐段比较且忽略大小写：Windows 路径不区分大小写，`strip_prefix` 区分，
    // 换个大小写就绕过去了
    let (path, dir) = (lower_components(&normalize(path)), lower_components(&normalize(dir)));
    if dir.is_empty() || !path.starts_with(&dir) {
        return false;
    }
    let rel = &path[dir.len()..];
    let Some(first) = rel.first() else { return false };
    if APP_SECRET_DIRS.iter().any(|d| d.eq_ignore_ascii_case(first)) {
        return true;
    }
    rel.len() == 1 && APP_SECRET_FILES.iter().any(|f| f.eq_ignore_ascii_case(first))
}

fn escapes_plugins_symlink(path: &Path, data_dir: &Path) -> bool {
    let plugins_dir = data_dir.join("plugins");
    if std::fs::symlink_metadata(&plugins_dir).is_err() {
        return false;
    }
    let Ok(canon_plugins) = plugins_dir.canonicalize() else {
        return true;
    };
    if std::fs::symlink_metadata(data_dir).is_ok() {
        let Ok(canon_data) = data_dir.canonicalize() else {
            return true;
        };
        if !starts_with_ignore_case(&canon_plugins, &canon_data) {
            return true;
        }
    }
    let norm_plugins = normalize(&plugins_dir);
    for anc in path.ancestors() {
        if !starts_with_ignore_case(&normalize(anc), &norm_plugins) {
            break;
        }
        if std::fs::symlink_metadata(anc).is_ok() {
            return anc
                .canonicalize()
                .map_or(true, |canon| !starts_with_ignore_case(&canon, &canon_plugins));
        }
    }
    false
}

/// 判定写/改路径的三级保护级别。
pub(crate) fn path_protection(path: &Path, data_dir: Option<&Path>) -> PathProtection {
    let path = normalize(path);
    // 先查 `.git` 等受保护目录（这样 `plugins/<x>/.git/**` 也永远是 HardBlock）
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(str::to_ascii_lowercase))
        .collect();
    for (i, part) in parts.iter().enumerate() {
        for dir in PROTECTED_DIRS {
            let mut want = dir.split('/');
            let first = want.next().unwrap_or_default();
            if part != first {
                continue;
            }
            if let Some(second) = want.next()
                && parts.get(i + 1).map(String::as_str) != Some(second)
            {
                continue;
            }
            return PathProtection::HardBlock;
        }
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && (PROTECTED_FILES.iter().any(|f| f.eq_ignore_ascii_case(name))
            // 点开头的环境变量文件都算（`.env`、`.env.local`、`.env.production` …）
            || name.eq_ignore_ascii_case(".env")
            || name.to_ascii_lowercase().starts_with(".env."))
    {
        return PathProtection::HardBlock;
    }
    if let Some(dir) = data_dir {
        let norm_dir = normalize(dir);
        if starts_with_ignore_case(&path, &norm_dir) {
            let dir_parts = lower_components(&norm_dir);
            let path_parts = lower_components(&path);
            let rel = &path_parts[dir_parts.len()..];
            if rel.len() == 1 && rel[0] == "mcp.json" {
                return PathProtection::Confirm;
            }
            // 子 agent / 会话的 worktree 就是它的工作目录：当普通路径处理，
            // 里面的 `.git`、`.env*` 等已由上面的通用规则拦住
            if rel.len() >= 3 && rel[0] == "worktrees" && !rel[1].starts_with('.') {
                return PathProtection::None;
            }
            if rel.first().map(String::as_str) == Some("plugins") {
                if escapes_plugins_symlink(&path, dir) {
                    return PathProtection::HardBlock;
                }
                if rel.len() >= 4
                    && !rel[1].starts_with('.')
                    && matches!(rel[2].as_str(), "skills" | "commands" | "agents")
                {
                    return PathProtection::PluginDeclarative;
                }
                return PathProtection::Confirm;
            }
            // 数据目录根下的文件（settings.json、permissions.json、各类 key）和 mcp-auth/ 是信任根：
            // 永远硬熔断；其余子目录（sessions/、cache/ …）降成确认卡
            let secret_dir = rel
                .first()
                .is_some_and(|f| APP_SECRET_DIRS.iter().any(|d| d.eq_ignore_ascii_case(f)));
            if rel.len() <= 1 || secret_dir {
                return PathProtection::HardBlock;
            }
            return PathProtection::Confirm;
        }
    }
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(".mcp.json"))
    {
        return PathProtection::Confirm;
    }
    PathProtection::None
}

/// 这个路径是不是受保护的（包含 `Confirm` 和 `HardBlock`，用于脚本正文预览过滤等）。
pub(crate) fn protected_path(path: &Path, data_dir: Option<&Path>) -> bool {
    matches!(path_protection(path, data_dir), PathProtection::Confirm | PathProtection::HardBlock)
}

/// `path` 是否在 `dir` 下（逐段比较、不分大小写：Windows 上 `C:\Users\Me` 和 `c:\users\me` 是同一处）。
pub(crate) fn starts_with_ignore_case(path: &Path, dir: &Path) -> bool {
    let lower = |p: &Path| -> Vec<String> {
        p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
    };
    let (path, dir) = (lower(path), lower(dir));
    !dir.is_empty() && path.starts_with(&dir)
}

/// 命令里如果有删除类命令指向关键路径，返回那个目标。
///
/// 只管「一句话就不可挽回」的情况：出现 `rm` / `rmdir` / `rd` / `del` / `Remove-Item`
/// 这类删除命令且带递归，目标（按最坏读法展开）是文件系统根、盘符根、家目录、
/// 工作目录本身或其父级、顶层目录。变量和命令替换展开结果不知道，不在这里判——
/// 留给分类器，它能看到上一句赋的值。
pub(super) fn critical_removal_target(command: &str, cwd: &Path) -> Option<String> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .map(|h| normalize(&h));
    let cwd = normalize(cwd);
    for (program, args) in removal_commands(command) {
        if !removes_recursively(&program, &args) {
            continue;
        }
        for arg in &args {
            if is_option(arg) {
                continue;
            }
            if let Some(target) = critical_target(arg, &cwd, home.as_deref()) {
                return Some(target);
            }
        }
    }
    None
}

/// 命令里所有「删除」类的片段：(程序名（小写，去掉路径和 .exe）, 参数)。
pub(super) fn removal_commands(command: &str) -> Vec<(String, Vec<String>)> {
    // 参数是临时字符串，程序名要单独持有，所以整体返回所有权
    let owned: Vec<(String, Vec<String>)> = command
        .split([';', '&', '|', '\n', '\r'])
        .filter_map(|segment| {
            let words: Vec<&str> = segment.split_whitespace().collect();
            // 跳过前置的 `sudo` / `time` / `A=1` 之类
            let start = words
                .iter()
                .position(|w| {
                    !matches!(*w, "sudo" | "time" | "nohup" | "nice" | "env" | "call")
                        && !w.contains('=')
                })
                .unwrap_or(0);
            let word = *words.get(start)?;
            let lower = word.trim_matches(['"', '\'']).to_ascii_lowercase();
            let lower = lower.rsplit(['/', '\\']).next().unwrap_or(&lower).to_string();
            let name = lower.trim_end_matches(".exe").to_string();
            if !matches!(name.as_str(), "rm" | "rmdir" | "rd" | "del" | "remove-item" | "erase") {
                return None;
            }
            let args = words[start + 1..]
                .iter()
                .map(|w| w.trim_matches(['"', '\'']).to_string())
                .collect();
            Some((name, args))
        })
        .collect();
    owned
}

pub(super) fn removes_recursively(program: &str, args: &[String]) -> bool {
    if matches!(program, "rmdir" | "rd") {
        return true;
    }
    args.iter().any(|a| {
        let a = a.to_ascii_lowercase();
        (a.starts_with('-') && (a.contains('r') || a == "--recursive" || a.contains("recurse")))
            || a == "/s"
    })
}

/// 参数是选项而不是路径：`-rf`、`--recursive`、`/s`、`/q`。
/// `/` 和 `/usr` 这种绝对路径不算。
pub(super) fn is_option(arg: &str) -> bool {
    if arg.starts_with('-') {
        return true;
    }
    // 形如 `/s`、`/q` 的：一个斜杠 + 一两个字母
    let rest = arg.strip_prefix('/').or_else(|| arg.strip_prefix('\\'));
    matches!(rest, Some(r) if !r.is_empty() && r.len() <= 2 && r.chars().all(|c| c.is_ascii_alphabetic()))
}

/// 一个删除目标是不是关键路径；是就返回它（给人看的原样）。
pub(super) fn critical_target(arg: &str, cwd: &Path, home: Option<&Path>) -> Option<String> {
    let arg = arg.trim();
    if arg.is_empty() || arg.contains("$(") || arg.contains('`') {
        return None;
    }
    if arg.contains('$') {
        return None;
    }
    // `~` / `~/*`：家目录本身
    if let Some(rest) = arg.strip_prefix('~')
        && (rest.is_empty() || rest == "/" || rest == "\\" || rest == "/*" || rest == "\\*")
    {
        return Some(arg.to_string());
    }
    // `/*`、`/`、`\`：文件系统根
    if matches!(arg, "/" | "//" | "\\" | "/*" | "\\*") {
        return Some(arg.to_string());
    }
    // 去掉结尾的通配 / 分隔符再判（`C:\*` → `C:\`，`D:/build/` → `D:/build`）
    let bare = arg.trim_end_matches(['*', '/', '\\']);
    if bare.is_empty() {
        return Some(arg.to_string());
    }
    let path = normalize(&if Path::new(bare).is_absolute() {
        PathBuf::from(bare)
    } else {
        cwd.join(bare)
    });
    // 文件系统根 / 盘符根（`/`、`C:\`）
    if path.parent().is_none() {
        return Some(arg.to_string());
    }
    // 顶层目录（`C:\Windows`、`/usr`）：删掉它等于毁掉系统
    if path.ancestors().count() <= 2 {
        return Some(arg.to_string());
    }
    // 家目录本身
    if home == Some(path.as_path()) {
        return Some(arg.to_string());
    }
    // 工作目录本身或它的某一级父目录
    if cwd.starts_with(&path) {
        return Some(arg.to_string());
    }
    None
}
