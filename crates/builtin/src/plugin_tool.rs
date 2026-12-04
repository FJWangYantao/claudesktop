//! 插件自管理（`plugin_manage` 工具）与内核侧热重载闭环。

use super::*;
use crate::tools::PluginOp;

impl Inner {
    /// 推算当前内核的数据目录：优先从配置的 `plugins_dir` / `mcp_config` / `rules` 父目录取，
    /// 再兜底走默认数据目录，保证测试里的隔离目录也按同一套路径规则判定。
    pub(super) fn data_dir(&self) -> Option<PathBuf> {
        self.plugins_dir
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| {
                self.mcp_config_path.as_deref().and_then(Path::parent).map(Path::to_path_buf)
            })
            .or_else(|| {
                self.rules.lock().unwrap().path().and_then(Path::parent).map(Path::to_path_buf)
            })
            .or_else(|| claudesktop_core::default_data_dir().ok())
    }

    /// 把新的启用插件集写入内核并同步到所有已打开的代码会话（不跨锁）。
    pub(super) fn apply_plugins(&self, plugins: Vec<Plugin>) {
        let servers = plugin_servers(&plugins);
        let snapshot = Arc::new(plugins);
        *self.plugins.lock().unwrap() = snapshot.clone();
        {
            let mut sessions = self.sessions.lock().unwrap();
            for state in sessions.values_mut() {
                if state.kind != SessionKind::Chat {
                    state.skills = snapshot
                        .iter()
                        .filter(|p| {
                            state
                                .plugins_enabled
                                .as_deref()
                                .is_none_or(|names| names.iter().any(|n| n == &p.name))
                        })
                        .flat_map(|p| p.skills.iter().cloned())
                        .collect();
                }
            }
        }
        // 只在插件的 MCP 服务变了时重连（`set_extra` 自身幂等）
        if self.mcp.set_extra(servers) {
            self.mcp.reload();
        }
    }

    /// 按当前插件目录重新发现全部插件、更新启用集合与所有会话技能，并通知桌面端同步 UI。
    pub(super) fn reload_plugins_now(&self, enable: &[String], disable: &[String]) -> Vec<Plugin> {
        let enabled_names = {
            let mut names = self.enabled_plugin_names.lock().unwrap();
            names.retain(|n| !disable.contains(n));
            for name in enable {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
            names.clone()
        };
        let discovered =
            self.plugins_dir.as_deref().map(claudesktop_core::plugin::discover).unwrap_or_default();
        let active: Vec<Plugin> = discovered
            .iter()
            .filter(|p| enabled_names.iter().any(|n| n == &p.name))
            .cloned()
            .collect();
        self.apply_plugins(active);
        self.emit(
            None,
            KernelEvent::PluginsChanged { enable: enable.to_vec(), disable: disable.to_vec() },
        );
        discovered
    }

    /// 若刚写/改过插件目录或 `mcp.json`，自动触发热重载，无需重启应用或手动点「重新扫描」。
    pub(super) fn maybe_hot_reload_after_write(&self, path: &Path) {
        if self.plugins_dir.as_deref().is_some_and(|dir| tools::starts_with_ignore_case(path, dir))
        {
            self.reload_plugins_now(&[], &[]);
        }
        if self.mcp_config_path.as_deref().is_some_and(|mcp| {
            tools::starts_with_ignore_case(path, mcp) && tools::starts_with_ignore_case(mcp, path)
        }) {
            self.mcp.reload();
        }
    }

    /// 执行 `plugin_manage` 工具动作。
    pub(super) fn run_plugin_manage(&self, op: &PluginOp) -> ToolOutput {
        let Some(dir) = self.plugins_dir.as_deref() else {
            return ToolOutput::fail("Plugins directory is not configured.", "找不到插件目录");
        };
        match op {
            PluginOp::List => {
                let discovered = claudesktop_core::plugin::discover(dir);
                let enabled = self.enabled_plugin_names.lock().unwrap().clone();
                if discovered.is_empty() {
                    return ToolOutput::ok(
                        format!("No plugins installed in {}.", dir.display()),
                        "暂无已安装插件",
                    );
                }
                let mut lines = vec![format!(
                    "Plugins directory: {} ({} installed, {} enabled)",
                    dir.display(),
                    discovered.len(),
                    discovered.iter().filter(|p| enabled.contains(&p.name)).count()
                )];
                for p in &discovered {
                    lines.push(format_plugin_entry(p, enabled.contains(&p.name)));
                }
                ToolOutput::ok(lines.join("\n"), format!("共 {} 个插件", discovered.len()))
            }
            PluginOp::Reload => {
                let discovered = self.reload_plugins_now(&[], &[]);
                let enabled = self.enabled_plugin_names.lock().unwrap().clone();
                let active_count = discovered.iter().filter(|p| enabled.contains(&p.name)).count();
                ToolOutput::ok(
                    format!(
                        "Reloaded plugins from {}: {} discovered, {} enabled.",
                        dir.display(),
                        discovered.len(),
                        active_count
                    ),
                    format!("已重载 {} 个插件（启用 {} 个）", discovered.len(), active_count),
                )
            }
            PluginOp::Create { name, version, description, files, overwrite, enable } => {
                let root = match claudesktop_core::plugin::create_local(
                    dir,
                    name,
                    version.as_deref(),
                    description.as_deref(),
                    files,
                    *overwrite,
                ) {
                    Ok(root) => root,
                    Err(err) => return ToolOutput::fail(err, "创建插件失败"),
                };
                let enable_list = if *enable { vec![name.clone()] } else { Vec::new() };
                let discovered = self.reload_plugins_now(&enable_list, &[]);
                let status = if *enable {
                    "enabled and active immediately (no restart needed)"
                } else {
                    "created and hot-scanned (currently disabled; call plugin_manage with action=\"enable\" to activate)"
                };
                let summary_line = discovered
                    .iter()
                    .find(|p| p.name == *name)
                    .map(|p| format_plugin_entry(p, *enable))
                    .unwrap_or_default();
                ToolOutput::ok(
                    format!(
                        "Created declarative plugin `{name}` at {} ({} file(s)); {status}.\n{summary_line}",
                        root.display(),
                        files.len()
                    ),
                    if *enable {
                        format!("已创建并启用插件「{name}」")
                    } else {
                        format!("已创建插件「{name}」")
                    },
                )
            }
            PluginOp::Install { url, subpath, folder } => {
                let installed = match subpath.as_deref() {
                    Some(sub) => {
                        let folder_name = match folder
                            .clone()
                            .map(Ok)
                            .unwrap_or_else(|| claudesktop_core::plugin_git::folder_name(url))
                        {
                            Ok(f) => f,
                            Err(err) => return ToolOutput::fail(err, "安装插件失败"),
                        };
                        claudesktop_core::plugin_git::install_subdir(dir, url, sub, &folder_name)
                    }
                    None => claudesktop_core::plugin_git::install(dir, url),
                };
                let repo = match installed {
                    Ok(repo) => repo,
                    Err(err) => return ToolOutput::fail(err, "安装插件失败"),
                };
                let discovered = self.reload_plugins_now(&[], &[]);
                let added: Vec<String> = discovered
                    .iter()
                    .filter(|p| p.repo.as_ref() == Some(&repo))
                    .map(|p| p.name.clone())
                    .collect();
                if added.is_empty() {
                    ToolOutput::ok(
                        format!(
                            "Cloned {url} into {}, but no plugins were discovered inside.",
                            repo.display()
                        ),
                        "仓库已克隆，但未发现插件",
                    )
                } else {
                    ToolOutput::ok(
                        format!(
                            "Installed plugin(s) from {url} into {}: {}. They are disabled by \
                             default for safety; call plugin_manage with action=\"enable\" when ready.",
                            repo.display(),
                            added.join(", ")
                        ),
                        format!("已安装插件：{}", added.join("、")),
                    )
                }
            }
            PluginOp::Update { name } => {
                let discovered = claudesktop_core::plugin::discover(dir);
                let Some(plugin) = discovered.into_iter().find(|p| p.name == *name) else {
                    return ToolOutput::fail(
                        format!("Plugin `{name}` was not found in {}.", dir.display()),
                        format!("找不到插件「{name}」"),
                    );
                };
                let Some(repo) = plugin.repo else {
                    return ToolOutput::fail(
                        format!(
                            "Plugin `{name}` at {} is not git-managed; edit its files directly or recreate it.",
                            plugin.root.display()
                        ),
                        "该插件不是从 git 安装的",
                    );
                };
                match claudesktop_core::plugin_git::update(&repo) {
                    Ok(out) => {
                        self.reload_plugins_now(&[], &[]);
                        ToolOutput::ok(
                            format!("Updated plugin `{name}` ({}):\n{out}", repo.display()),
                            format!("已更新插件「{name}」"),
                        )
                    }
                    Err(err) => ToolOutput::fail(err, "更新插件失败"),
                }
            }
            PluginOp::Remove { name } => {
                let discovered = claudesktop_core::plugin::discover(dir);
                let Some(plugin) = discovered.iter().find(|p| p.name == *name) else {
                    return ToolOutput::fail(
                        format!("Plugin `{name}` was not found in {}.", dir.display()),
                        format!("找不到插件「{name}」"),
                    );
                };
                let Some(target) = plugin.install_dir(dir) else {
                    return ToolOutput::fail(
                        format!("Cannot locate installation folder for plugin `{name}`."),
                        "定位插件目录失败",
                    );
                };
                let disable: Vec<String> = discovered
                    .iter()
                    .filter(|p| p.install_dir(dir).as_ref() == Some(&target))
                    .map(|p| p.name.clone())
                    .collect();
                if let Err(err) = claudesktop_core::plugin::remove(dir, &target) {
                    return ToolOutput::fail(err, "删除插件失败");
                }
                self.reload_plugins_now(&[], &disable);
                ToolOutput::ok(
                    format!("Removed {} (disabled: {}).", target.display(), disable.join(", ")),
                    format!("已删除插件「{name}」"),
                )
            }
            PluginOp::Enable { name } => {
                let before = claudesktop_core::plugin::discover(dir);
                if !before.iter().any(|p| p.name == *name) {
                    let available: Vec<&str> = before.iter().map(|p| p.name.as_str()).collect();
                    return ToolOutput::fail(
                        format!(
                            "Plugin `{name}` was not found in {}. Available: {}",
                            dir.display(),
                            if available.is_empty() {
                                "(none)".to_string()
                            } else {
                                available.join(", ")
                            }
                        ),
                        format!("找不到插件「{name}」"),
                    );
                }
                let discovered = self.reload_plugins_now(std::slice::from_ref(name), &[]);
                let info = discovered
                    .iter()
                    .find(|p| p.name == *name)
                    .map(|p| format_plugin_entry(p, true))
                    .unwrap_or_default();
                ToolOutput::ok(
                    format!(
                        "Enabled plugin `{name}`; changes are active immediately without restarting.\n{info}"
                    ),
                    format!("已启用插件「{name}」"),
                )
            }
            PluginOp::Disable { name } => {
                self.reload_plugins_now(&[], std::slice::from_ref(name));
                ToolOutput::ok(
                    format!("Disabled plugin `{name}`; changes are active immediately."),
                    format!("已停用插件「{name}」"),
                )
            }
        }
    }
}

/// 格式化插件列表条目：绝不输出 MCP 的 `env` 或 `headers` 凭据字段。
fn format_plugin_entry(p: &Plugin, enabled: bool) -> String {
    let state = if enabled { "enabled" } else { "disabled" };
    let version = p.version.as_deref().unwrap_or("-");
    let source = if p.repo.is_some() { "git" } else { "local" };
    let mut parts = Vec::new();
    if !p.skills.is_empty() {
        let names: Vec<&str> = p.skills.iter().map(|s| s.name.as_str()).collect();
        parts.push(format!("skills=[{}]", names.join(", ")));
    }
    if !p.commands.is_empty() {
        let names: Vec<&str> = p.commands.iter().map(|c| c.name.as_str()).collect();
        parts.push(format!("commands=[{}]", names.join(", ")));
    }
    if !p.agents.is_empty() {
        let names: Vec<&str> = p.agents.iter().map(|a| a.name.as_str()).collect();
        parts.push(format!("agents=[{}]", names.join(", ")));
    }
    if !p.hooks.is_empty() {
        parts.push(format!("hooks={}", p.hooks.len()));
    }
    if !p.mcp_servers.is_empty() {
        let names: Vec<&str> = p.mcp_servers.iter().map(|m| m.name.as_str()).collect();
        parts.push(format!("mcp=[{}]", names.join(", ")));
    }
    let caps = if parts.is_empty() { "no capabilities".into() } else { parts.join("; ") };
    let desc = p.display_description();
    let desc = if desc.is_empty() { String::new() } else { format!(" — {desc}") };
    let problems = if p.problems.is_empty() {
        String::new()
    } else {
        format!(" [problems: {}]", p.problems.join("; "))
    };
    format!(
        "- {} (v{}, {}, {}, root: {}): {}{}{}",
        p.name,
        version,
        state,
        source,
        p.root.display(),
        caps,
        desc,
        problems
    )
}
