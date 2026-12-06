//! 工具调用的分发：按名字路由到具体工具、并行执行、权限与检查点、子任务。

use super::*;

/// 写入和两侧快照共用锁。不同子会话和内核档案可能指向同一工作目录。
pub(super) static FILE_WRITES: Mutex<()> = Mutex::new(());

struct PreparedTool {
    id: String,
    action: Result<Action, String>,
    title: String,
    baseline: Option<Option<String>>,
}

impl Inner {
    /// 执行一次工具调用（含权限判定），并把进度报给 UI。
    pub(super) fn run_tool(
        &self,
        session: &str,
        cwd: &Path,
        call: &ToolCall,
        flag: &Arc<AtomicBool>,
        routed: bool,
        declared: &[ToolSpec],
    ) -> ToolOutput {
        // 聊天会话：不在名单里的工具一律回错误结果（模型照着续接前的文字瞎编、
        // 或者别家模型幻觉都会走到这里），不进 authorize
        if tools::exposure(&call.function.name) == tools::Exposure::Deferred {
            // 记下这一步用到了它：下一轮的工具预算排序把它排最前
            self.touch_tool(session, &call.function.name);
        }
        if let Some(output) = self.tool_denial(session, &call.function.name, routed) {
            return output;
        }
        if tools::is_browser_tool(&call.function.name) && self.chat_web_of(session).is_none() {
            self.unlock_browser_family(session);
        }
        let stopped = || flag.load(Ordering::SeqCst);
        // 待办清单不碰文件、不用授权，也不占一行工具：直接换掉界面上的计划（子会话没有这个工具）
        if call.function.name == tools::TODO_WRITE && self.tool_allowed(session, tools::TODO_WRITE)
        {
            return match tools::parse_todos(&call.function.arguments) {
                Ok(entries) => {
                    let summary = tools::todo_summary(&entries);
                    if let Some(state) = self.sessions.lock().unwrap().get_mut(session) {
                        state.todos = entries.clone();
                    }
                    self.emit(Some(session), KernelEvent::PlanReplaced { entries });
                    ToolOutput::ok(format!("Todo list updated: {summary}"), summary)
                }
                Err(message) => ToolOutput::fail(message, "参数无效"),
            };
        }
        // 向用户提问：不碰文件、不用授权，也不占一行工具（卡片自己就是那一行）。
        // 子会话没有这个工具（没人看得到它的问题），`tool_allowed` 会拦住
        if call.function.name == tools::ASK_USER && self.tool_allowed(session, tools::ASK_USER) {
            return self.ask_user(session, &call.function.arguments, &stopped);
        }
        // 找工具：不碰文件、不用授权，也不占一行工具行（它只换下一轮声明给模型的清单）。
        // 子会话不参与工具分层（工具按角色白名单给），直接回一句
        if call.function.name == tools::TOOL_SEARCH
            && self.tool_allowed(session, tools::TOOL_SEARCH)
        {
            if self.is_subagent(session) {
                return ToolOutput::fail(
                    "A subagent has no tool_search: its tools are fixed by the role it was \
                     started with. Work with what you have.",
                    "子任务里没有这个工具",
                );
            }
            return self.search_tools(session, &call.function.arguments, routed, declared);
        }
        // 记忆不出网、不用授权：直接写 memory.json（见 memory 模块）。但它是写文件，
        // Plan 模式（只读）不给（工具列表里也没有，这里挡住模型硬调的）
        if call.function.name == tools::MEMORY_WRITE
            && self.tool_allowed(session, tools::MEMORY_WRITE)
        {
            if self.mode(session) == MODE_PLAN {
                return ToolOutput::fail(
                    "Plan mode is active: memory_write is not available. Present a plan instead.",
                    "计划模式不能记",
                );
            }
            return self.remember(session, cwd, &call.function.arguments);
        }
        // 查记忆只读（哪种模式都能用）；删记忆是写文件，Plan 模式下不给
        if call.function.name == tools::MEMORY_SEARCH
            && self.tool_allowed(session, tools::MEMORY_SEARCH)
        {
            return self.search_memory(cwd, &call.function.arguments);
        }
        if call.function.name == tools::MEMORY_FORGET
            && self.tool_allowed(session, tools::MEMORY_FORGET)
        {
            if self.mode(session) == MODE_PLAN {
                return ToolOutput::fail(
                    "Plan mode is active: memory_forget is not available. Present a plan instead.",
                    "计划模式不能删记忆",
                );
            }
            return self.forget_memory(session, cwd, &call.function.arguments);
        }
        let prepared = self.start_tool(session, cwd, call, None);
        self.finish_tool(session, cwd, call, prepared, flag)
    }

    fn tool_denial(&self, session: &str, name: &str, routed: bool) -> Option<ToolOutput> {
        if tools::is_browser_tool(name) {
            if self.browser.is_none() {
                return Some(ToolOutput::fail(
                    "The built-in browser is not available in this environment.",
                    "内置浏览器不可用",
                ));
            }
            if self.is_subagent(session) {
                return Some(ToolOutput::fail(
                    "Subagents cannot control the built-in browser.",
                    "子任务不可操作内置浏览器",
                ));
            }
        }
        if routed && !orchestrator::allows(name) {
            return Some(ToolOutput::fail(
                "Use the tools in this conversation to do the work directly.",
                "本轮在当前会话内执行",
            ));
        }
        let web = self.chat_web_of(session)?;
        (!tools::chat_allows(web, name)).then(|| {
            ToolOutput::fail(
                "This tool is not available in a chat conversation.",
                "聊天里没有这个工具",
            )
        })
    }

    /// 首次调用任一 `browser_*` 工具时把同系列兄弟工具一并载入本会话（下一轮请求即可直用）。
    fn unlock_browser_family(&self, session: &str) {
        let writable = self.mode(session) != MODE_PLAN;
        let names = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(session) else {
                return;
            };
            let prev = state.loaded_tools.len();
            let browser_specs = tools::browser_specs(writable);
            let allowed: Vec<&str> = browser_specs
                .iter()
                .filter_map(|spec| spec["function"]["name"].as_str())
                .filter(|name| tools::exposure(name) == tools::Exposure::Deferred)
                .collect();
            state.step_seq += allowed.len() as u64;
            for (rank, name) in allowed.into_iter().enumerate() {
                if !state.loaded_tools.iter().any(|item| item == name) {
                    state.loaded_tools.push(name.to_string());
                }
                state.tool_last_step.insert(name.to_string(), state.step_seq - rank as u64);
            }
            (state.loaded_tools.len() != prev).then(|| state.loaded_tools.clone())
        };
        if let Some(names) = names {
            self.emit(Some(session), KernelEvent::ToolsLoaded { names });
        }
    }

    /// `tool_search`：把没直接声明的工具找出来，并加载进本会话（下一次请求起生效）。
    ///
    /// 返回里必须说清楚「这一步已经发完了，下一轮才能调」：模型拿到工具结果时这一步的
    /// 请求已经发出去了，它在同一步里再调刚搜到的工具只会报「不在名单里」。
    fn search_tools(
        &self,
        session: &str,
        arguments: &str,
        routed: bool,
        declared: &[ToolSpec],
    ) -> ToolOutput {
        let query = match tools::parse_tool_search(arguments) {
            Ok(query) => query,
            Err(message) => return ToolOutput::fail(message, "参数无效"),
        };
        let candidates = self.tool_candidates(session, routed, declared);
        let found = tools::search(&query, &candidates);
        if found.is_empty() {
            return ToolOutput::ok(
                format!(
                    "No tool matches \"{query}\". Try different words (a tool name or what you want \
                     to do). Tools already available in this request are omitted from search."
                ),
                format!("没找到「{query}」"),
            );
        }
        // 并进本会话的名单（去重），再把完整名单落进日志：续接 / 回退时内核从这里把名单还回去
        let names = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(session) else {
                return ToolOutput::fail("This session is gone.", "会话已结束");
            };
            let previous_count = state.loaded_tools.len();
            // 给最匹配的结果最新的序号，让它优先进入下一次请求。
            state.step_seq += found.len() as u64;
            for (rank, name) in found.iter().enumerate() {
                if !state.loaded_tools.contains(name) {
                    state.loaded_tools.push(name.clone());
                }
                state.tool_last_step.insert(name.clone(), state.step_seq - rank as u64);
            }
            (state.loaded_tools.len() != previous_count).then(|| state.loaded_tools.clone())
        };
        if let Some(names) = names {
            self.emit(Some(session), KernelEvent::ToolsLoaded { names });
        }
        let lines: Vec<String> = found
            .iter()
            .map(|name| match candidates.iter().find(|(candidate, _)| candidate == name) {
                Some((_, description)) => format!("- {name}: {description}"),
                None => format!("- {name}"),
            })
            .collect();
        ToolOutput::ok(
            format!(
                "Loaded {} tool(s) for your NEXT request (their full schemas will be added to \
                 your callable tools):\n{}\n\nCall them directly on your next turn. If one is \
                 still missing, search for its exact name.",
                found.len(),
                lines.join("\n")
            ),
            format!("找到 {} 个工具：{}", found.len(), found.join("、")),
        )
    }

    /// `tool_search` 的候选语料：这个会话「能拿但还没声明」的工具（名字, 说明）。
    ///
    /// 搜索排除当前请求声明的工具，已加载但因预算未声明的可以再次搜到。
    fn tool_candidates(
        &self,
        session: &str,
        routed: bool,
        declared: &[ToolSpec],
    ) -> Vec<(String, String)> {
        let (disabled, plugin_scope) = {
            let sessions = self.sessions.lock().unwrap();
            sessions
                .get(session)
                .map(|s| (s.mcp_disabled.clone(), s.plugins_enabled.clone()))
                .unwrap_or_default()
        };
        let writable = self.mode(session) != MODE_PLAN;
        let mut candidates: Vec<_> = tools::specs_with_browser(
            writable,
            self.browser.is_some() && !self.is_subagent(session),
        )
        .iter()
        .map(|spec| {
            (
                subagent::spec_name(spec).to_string(),
                spec["function"]["description"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
        candidates.extend(self.mcp.descriptions(writable, &disabled));
        if !routed {
            let task = subagent::spec(&self.agents(plugin_scope.as_deref()));
            candidates.push((
                subagent::TASK.to_string(),
                task["function"]["description"].as_str().unwrap_or_default().to_string(),
            ));
            for spec in subagent::child_specs() {
                candidates.push((
                    subagent::spec_name(&spec).to_string(),
                    spec["function"]["description"].as_str().unwrap_or_default().to_string(),
                ));
            }
        }
        let declared: std::collections::HashSet<_> =
            declared.iter().map(|spec| subagent::spec_name(spec)).collect();
        candidates
            .into_iter()
            .filter(|(name, _)| tools::exposure(name) == tools::Exposure::Deferred)
            .filter(|(name, _)| !declared.contains(name.as_str()))
            .collect()
    }

    /// `memory_write`：写进全局或项目的 `memory.json`，报 `MemoryChanged`。
    /// 读写文件失败不让工具失败——把原因回给模型，免得它反复重试。
    pub(super) fn remember(&self, session: &str, cwd: &Path, arguments: &str) -> ToolOutput {
        use claudesktop_core::memory;
        let (scope, entry) = match tools::parse_memory(arguments) {
            Ok(parsed) => parsed,
            Err(message) => return ToolOutput::fail(message, "参数无效"),
        };
        // 聊天会话没有工作目录：一律记到全局，不会往 `<数据目录>/chat/.claudesktop/` 里写
        let scope = if self.is_chat(session) { memory::Scope::Global } else { scope };
        let (path, scope_name) = match scope {
            memory::Scope::Global => (self.memory_path.clone(), "global"),
            memory::Scope::Project => (Some(memory::project_file_or(cwd)), "project"),
        };
        let Some(path) = path else {
            return ToolOutput::fail(
                "Could not find the data directory, so the note was not saved.",
                "没能保存",
            );
        };
        let mut entry = entry;
        entry.source =
            Some(memory::Source { session: session.to_string(), turn: self.turn_number(session) });
        // 项目记忆在项目目录里（进 git）：和别的写文件工具一样，前后各读一次交给检查点，回退时还原
        let before =
            (scope == memory::Scope::Project).then(|| checkpoint::read_snapshot(&path)).flatten();
        // 读 → 改 → 写全程持锁（几个会话、设置页同时改不会互相覆盖）；读不了就不动文件，
        // 格式坏了挪到旁边再记（不覆盖之前挪开的）
        let used_ids = self.used_ids(session);
        let result = memory::update(&path, memory::OnBroken::MoveAside, |entries| {
            let updated = memory::upsert(entries, entry.clone());
            memory::enforce_limits(entries, scope.max_entries());
            // 顺手把这一轮带进过上下文的那些标成刚用过：淘汰时先挑最久没用的
            memory::mark_used(entries, &used_ids, memory::now_ms());
            (updated, entries.len())
        });
        if let Some(before) = before
            && let Some(after) = checkpoint::read_snapshot(&path)
            && before != after
        {
            let file = path.to_string_lossy().into_owned();
            self.emit(Some(session), KernelEvent::FileChanged { path: file, before, after });
        }
        match result {
            Ok(((updated, count), notice)) => {
                if let Some(notice) = notice {
                    self.emit(Some(session), KernelEvent::Notice(notice));
                }
                self.emit(
                    Some(session),
                    KernelEvent::MemoryChanged { scope: scope_name.into(), count },
                );
                let verb = if updated { "Updated" } else { "Saved" };
                let scope = match scope_name {
                    "global" => "every project",
                    _ => "this project",
                };
                ToolOutput::ok(
                    format!("{verb} for {scope}: {}", entry.text),
                    format!("记下了：{}", entry.text),
                )
            }
            Err(text) => {
                self.emit(Some(session), KernelEvent::Notice(text.clone()));
                ToolOutput::fail(text, "没能保存")
            }
        }
    }

    /// 这一轮带进过上下文的条目 id（`used_ms` 据此刷新）。
    pub(super) fn used_ids(&self, session: &str) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap()
            .get(session)
            .map(|s| s.memory_used.clone())
            .unwrap_or_default()
    }

    /// `memory_search`：在两份记忆里按词找，返回命中的条目（只读，不用授权）。
    pub(super) fn search_memory(&self, cwd: &Path, arguments: &str) -> ToolOutput {
        use claudesktop_core::memory;
        let (query, where_) = match tools::parse_memory_query(tools::MEMORY_SEARCH, arguments) {
            Ok(parsed) => parsed,
            Err(message) => return ToolOutput::fail(message, "参数无效"),
        };
        // (属于哪个范围, 条目)；两份文件都是现读（界面里的增删立刻生效）
        let mut found: Vec<(memory::Scope, memory::Entry)> = Vec::new();
        if where_.includes(memory::Scope::Project) {
            let (entries, _) = memory::load(&memory::project_file_or(cwd));
            found.extend(entries.into_iter().map(|e| (memory::Scope::Project, e)));
        }
        if where_.includes(memory::Scope::Global) {
            let (entries, _) = self.memory_path.as_deref().map(memory::load).unwrap_or_default();
            found.extend(entries.into_iter().map(|e| (memory::Scope::Global, e)));
        }
        let by_entry: std::collections::HashMap<&str, memory::Scope> =
            found.iter().map(|(scope, e)| (e.id.as_str(), *scope)).collect();
        let ordered: Vec<&memory::Entry> = found.iter().map(|(_, e)| e).collect();
        let hits: Vec<(&memory::Entry, usize)> = memory::ranked(ordered, &query, memory::MIN_SCORE);
        if hits.is_empty() {
            return ToolOutput::ok(
                format!("No saved note matches \"{query}\"."),
                format!("没有匹配「{query}」的记忆"),
            );
        }
        let lines: Vec<String> = hits
            .iter()
            .take(tools::MEMORY_SEARCH_MAX)
            .map(|(entry, _)| {
                let scope = by_entry.get(entry.id.as_str()).copied().unwrap_or_default();
                let where_ = match scope {
                    memory::Scope::Global => "global",
                    memory::Scope::Project => "project",
                };
                let source = entry
                    .source
                    .as_ref()
                    .map(|s| format!(" — saved in session {} (turn {})", s.session, s.turn))
                    .unwrap_or_default();
                format!("- [{}] {}{source}", where_, entry.text)
            })
            .collect();
        ToolOutput::ok(
            format!("Saved notes matching \"{query}\":\n{}", lines.join("\n")),
            format!("找到 {} 条记忆", lines.len()),
        )
    }

    /// `memory_forget`：删掉本会话记下的、和 `query` 对得上的条目（别的会话记下的删不掉，
    /// 免得误删别人的；界面里可以删任意一条）。
    pub(super) fn forget_memory(&self, session: &str, cwd: &Path, arguments: &str) -> ToolOutput {
        use claudesktop_core::memory;
        let (query, where_) = match tools::parse_memory_query(tools::MEMORY_FORGET, arguments) {
            Ok(parsed) => parsed,
            Err(message) => return ToolOutput::fail(message, "参数无效"),
        };
        // 主会话 ID（子会话记不下东西，也就没有能删的）
        let owner = subagent::split_id(session).map_or(session, |(parent, _)| parent);
        let mut removed: Vec<String> = Vec::new();
        let mut failed: Option<String> = None;
        let mut scopes: Vec<(memory::Scope, Option<PathBuf>)> = Vec::new();
        if where_.includes(memory::Scope::Project) {
            scopes.push((memory::Scope::Project, Some(memory::project_file_or(cwd))));
        }
        if where_.includes(memory::Scope::Global) {
            scopes.push((memory::Scope::Global, self.memory_path.clone()));
        }
        for (scope, path) in scopes {
            // 文件还没建过 = 没有可删的；别为一次空删除在项目里新建 `.claudesktop/memory.json`
            let Some(path) = path.filter(|p| p.is_file()) else {
                continue;
            };
            // 项目记忆进 git：和别的写文件工具一样交给检查点，回退时还原
            let before = (scope == memory::Scope::Project)
                .then(|| checkpoint::read_snapshot(&path))
                .flatten();
            let result = memory::update(&path, memory::OnBroken::Refuse, |entries| {
                // 删掉的是哪些（正文）：删之前记下，删之后对比，和 `forget` 的判据永远一致
                let texts: Vec<(String, String)> =
                    entries.iter().map(|e| (e.id.clone(), e.text.clone())).collect();
                let count = memory::forget(entries, &query, Some(owner));
                let gone: Vec<String> = texts
                    .into_iter()
                    .filter(|(id, _)| !entries.iter().any(|e| &e.id == id))
                    .map(|(_, text)| text)
                    .collect();
                (count, entries.len(), gone)
            });
            if let Some(before) = before
                && let Some(after) = checkpoint::read_snapshot(&path)
                && before != after
            {
                let file = path.to_string_lossy().into_owned();
                self.emit(Some(session), KernelEvent::FileChanged { path: file, before, after });
            }
            match result {
                Ok(((count, total, texts), _)) => {
                    if count > 0 {
                        self.emit(
                            Some(session),
                            KernelEvent::MemoryChanged { scope: scope.name().into(), count: total },
                        );
                    }
                    removed.extend(texts);
                }
                Err(text) => failed = Some(text),
            }
        }
        if !removed.is_empty() {
            return ToolOutput::ok(
                format!("Deleted {} note(s): {}", removed.len(), removed.join("; ")),
                format!("删掉了：{}", removed.join("；")),
            );
        }
        if let Some(text) = failed {
            self.emit(Some(session), KernelEvent::Notice(text.clone()));
            return ToolOutput::fail(text, "没能删除");
        }
        ToolOutput::ok(
            "No note saved by this session matches that, so nothing was deleted. Only notes \
             saved in this same session can be deleted here; notes from earlier sessions can be \
             deleted on the settings page (Memory)."
                .to_string(),
            "没有可删的记忆（只能删本会话记下的）".to_string(),
        )
    }

    /// 一步里的全部调用：连续的只读调用和子任务（`task`）一起并行跑，其余依次执行；结果按调用顺序返回。
    /// 中途被取消时返回 None。
    pub(super) fn run_tools(
        &self,
        session: &str,
        cwd: &Path,
        calls: &[ToolCall],
        flag: &Arc<AtomicBool>,
        routed: bool,
        declared: &[ToolSpec],
    ) -> Option<Vec<ToolOutput>> {
        let mut outputs = Vec::with_capacity(calls.len());
        let mut rest = calls;
        while !rest.is_empty() {
            let n = rest
                .iter()
                .take_while(|c| {
                    let name = &c.function.name;
                    tools::parallel_safe(name) || name == subagent::TASK
                })
                .count()
                .min(PARALLEL_TOOLS);
            if n < 2 {
                let output = self.run_tool(session, cwd, &rest[0], flag, routed, declared);
                let halt = output.stop_turn;
                outputs.push(output);
                rest = &rest[1..];
                // 用户在提问卡片上选了「自己说」/ 取消：同一步后面的调用不再执行，
                // 只补上结果（tool_calls 后面必须跟着对应的 tool 消息）
                if halt {
                    outputs.extend(rest.iter().map(|call| self.skip_tool(session, call)));
                    break;
                }
            } else {
                let (group, tail) = rest.split_at(n);
                // 先按顺序报出全部工具行，界面上的顺序和模型的调用顺序一致
                let mut task_ids = std::collections::HashSet::new();
                let started: Vec<_> = group
                    .iter()
                    .map(|call| match self.tool_denial(session, &call.function.name, routed) {
                        Some(output) => Err(output),
                        None => {
                            let duplicate =
                                call.function.name == subagent::TASK && !task_ids.insert(&call.id);
                            let id = duplicate.then(|| self.unique_subagent_id(session, None));
                            Ok(self.start_tool(session, cwd, call, id))
                        }
                    })
                    .collect();
                outputs.extend(std::thread::scope(|s| {
                    let handles: Vec<_> = group
                        .iter()
                        .zip(started)
                        .map(|(call, prepared)| {
                            s.spawn(move || match prepared {
                                Ok(prepared) => {
                                    self.finish_tool(session, cwd, call, prepared, flag)
                                }
                                Err(output) => output,
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| ToolOutput::fail("tool crashed", "出错"))
                        })
                        .collect::<Vec<_>>()
                }));
                rest = tail;
            }
            if flag.load(Ordering::SeqCst) {
                return None;
            }
        }
        Some(outputs)
    }

    /// 用户叫停后没执行的调用：报一行失败的工具（续接时历史里也有它的结果），回给模型说明原因。
    pub(super) fn skip_tool(&self, session: &str, call: &ToolCall) -> ToolOutput {
        let content = "Not executed: the user stopped this turn at your question.";
        self.emit(
            Some(session),
            KernelEvent::ToolCallStarted {
                id: call.id.clone(),
                title: call.function.name.clone(),
                status: "failed".into(),
                kind: "other".into(),
                parent: None,
            },
        );
        self.emit(
            Some(session),
            KernelEvent::ToolCallUpdated {
                id: call.id.clone(),
                title: None,
                status: Some("failed".into()),
                raw_output: Some("用户停在了提问，未执行".into()),
                output: Some(claudesktop_core::output_preview(content)),
            },
        );
        ToolOutput::fail(content, "用户停在了提问，未执行")
    }

    /// 解析调用并报出工具行（改动类先带上 diff 预览）。
    fn start_tool(
        &self,
        session: &str,
        cwd: &Path,
        call: &ToolCall,
        id: Option<String>,
    ) -> PreparedTool {
        let name = &call.function.name;
        let id = id.unwrap_or_else(|| {
            if name == subagent::TASK {
                self.unique_subagent_id(session, Some(&call.id))
            } else {
                call.id.clone()
            }
        });
        let action = if !self.tool_allowed(session, name) {
            Err(format!("Tool `{name}` is not available to this subagent"))
        } else if mcp::is_mcp_tool(name) {
            self.mcp_action(session, name, &call.function.arguments)
        } else {
            Action::parse(name, &call.function.arguments, cwd)
        };
        // 聊天会话里抓网页不问用户（见 `authorize`），所以只许访问公网
        let action = action.map(|mut a| {
            if let Action::Fetch { public_only, .. } = &mut a {
                *public_only = self.is_chat(session);
            }
            a
        });
        let (title, kind) = match &action {
            Ok(Action::PluginManage { op }) => (
                tools::plugin_action_title(op, self.plugins_dir.as_deref()),
                action.as_ref().unwrap().kind(),
            ),
            Ok(a) => (a.title(cwd), a.kind()),
            Err(_) => (call.function.name.clone(), "other"),
        };
        self.emit(
            Some(session),
            KernelEvent::ToolCallStarted {
                id: id.clone(),
                title: title.clone(),
                status: "pending".into(),
                kind: kind.into(),
                parent: None,
            },
        );
        // 预览和冲突校验共用一份基线；等审批期间不持写锁。
        let baseline = action.as_ref().ok().and_then(|action| {
            let path = action.written_path()?;
            let before = {
                let _write = FILE_WRITES.lock().unwrap();
                checkpoint::read_snapshot(path)
            };
            if let Some(diff) =
                before.as_ref().and_then(|old| action.preview_from(cwd, old.as_deref()))
            {
                self.emit(Some(session), KernelEvent::ToolCallDiff { id: id.clone(), diff });
            }
            before
        });
        PreparedTool { id, action, title, baseline }
    }

    /// 执行内置工具；写文件 / 改文件前后各读一次，交给 UI 存检查点（回退时还原）。
    fn run_checkpointed(
        &self,
        session: &str,
        call_id: &str,
        action: &Action,
        stopped: &dyn Fn() -> bool,
        keep: Option<&tools::KeepHunks>,
        baseline: Option<Option<String>>,
    ) -> ToolOutput {
        let target = action.written_path().map(Path::to_path_buf);
        let _write = target.as_ref().map(|_| FILE_WRITES.lock().unwrap());
        if stopped() {
            return ToolOutput::fail("cancelled", "已中断");
        }
        let before = target.as_deref().and_then(checkpoint::read_snapshot);
        if baseline.is_some() && baseline != before {
            return ToolOutput::fail(
                "The file changed after this tool call started. Read it again before editing.",
                "文件已变化，请重新读取后修改",
            );
        }
        // 后台任务记在这个会话名下（事件里按会话分组）
        bgtasks::set_current(self.kernel_id, session);
        if let Action::ShellBackground { command, cwd, on_complete } = action {
            let followup = if let Some(instruction) = on_complete {
                if self.is_subagent(session) {
                    return ToolOutput::fail(
                        "Automatic follow-up requires a main session.",
                        "子会话不支持自动续办",
                    );
                }
                let origin =
                    self.sessions.lock().unwrap().get(session).and_then(|s| s.turn.clone());
                let Some(origin) = origin.filter(|_| !stopped()) else {
                    return ToolOutput::fail("cancelled", "已中断");
                };
                Some(bgtasks::Followup { instruction: instruction.clone(), origin })
            } else {
                None
            };
            return tools::start_background(
                command,
                cwd,
                followup,
                self.capture_goal_command(session, command, cwd),
                stopped,
            );
        }
        let progress = |output| {
            let id = call_id.to_string();
            self.emit(Some(session), KernelEvent::ToolCallProgress { id, output });
        };
        if let Action::Shell { command, cwd, timeout } = action {
            let evidence = self.capture_goal_command(session, command, cwd);
            let (output, exit_code) =
                tools::run_shell_with_status(command, cwd, *timeout, stopped, &progress);
            if let Some(evidence) = evidence {
                evidence.finish(exit_code);
            }
            return output;
        }
        let output = action.run(stopped, &progress, keep);
        if let (Some(path), Some(before)) = (target, before)
            && let Some(after) = checkpoint::read_snapshot(&path)
            && before != after
        {
            self.record_goal_file_change(session, &path);
            self.maybe_hot_reload_after_write(&path);
            let path = path.to_string_lossy().into_owned();
            self.emit(Some(session), KernelEvent::FileChanged { path, before, after });
        }
        output
    }

    /// 模型调的 MCP 工具 → 动作；服务器没连上或没有这个工具时的错误回给模型。
    fn mcp_action(&self, session: &str, name: &str, arguments: &str) -> Result<Action, String> {
        let (server, tool, read_only) = self.mcp.lookup(name).ok_or_else(|| {
            format!("Unknown tool `{name}` (its MCP server may have disconnected)")
        })?;
        if self
            .sessions
            .lock()
            .unwrap()
            .get(session)
            .is_none_or(|state| state.mcp_disabled.contains(&server))
        {
            return Err(format!("MCP server `{server}` is disabled for this session."));
        }
        let args = if arguments.trim().is_empty() { "{}" } else { arguments };
        let arguments: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments for {name}: {e}"))?;
        Ok(Action::Mcp { server, tool, arguments, read_only })
    }

    /// 授权、执行，并报告结果。
    fn finish_tool(
        &self,
        session: &str,
        cwd: &Path,
        call: &ToolCall,
        prepared: PreparedTool,
        flag: &Arc<AtomicBool>,
    ) -> ToolOutput {
        let stopped = || flag.load(Ordering::SeqCst);
        if stopped() {
            return ToolOutput::fail("cancelled", "已中断");
        }
        let PreparedTool { id, action, title, baseline } = prepared;
        let tool_input: Value =
            serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
        let hook_input = |extra: Option<(&str, Value)>| {
            let mut input = json!({"tool_name": call.function.name, "tool_input": tool_input});
            if let Some((key, value)) = extra {
                input[key] = value;
            }
            input
        };
        // 插件的「执行工具前」钩子在授权之前：被拦下就不问用户了
        let blocked = match &action {
            Ok(_) => {
                self.run_hooks(
                    session,
                    cwd,
                    HookEvent::PreToolUse,
                    Some(&call.function.name),
                    hook_input(None),
                )
                .1
            }
            Err(_) => None,
        };
        let mut output = match action {
            Err(message) => ToolOutput::fail(message, "参数无效"),
            Ok(_) if blocked.is_some() => ToolOutput::fail(
                format!("Blocked by a plugin hook: {}", blocked.unwrap_or_default()),
                "插件钩子拦下",
            ),
            Ok(action) => {
                let verdict = self.authorize(session, cwd, &action, &title, &id, &stopped);
                match verdict {
                    Verdict::Allow | Verdict::Partial(_) => {
                        if stopped() {
                            return ToolOutput::fail("cancelled", "已中断");
                        }
                        self.emit(
                            Some(session),
                            KernelEvent::ToolCallUpdated {
                                id: id.clone(),
                                title: None,
                                status: Some("in_progress".into()),
                                raw_output: None,
                                output: None,
                            },
                        );
                        // 按块同意：只写这几块（其余块留着旧内容）
                        let keep = match verdict {
                            Verdict::Partial(keep) => Some(keep),
                            _ => None,
                        };
                        match &action {
                            Action::Mcp { server, tool, arguments, .. } => {
                                self.mcp.call(server, tool, arguments.clone(), &stopped)
                            }
                            Action::Task { description, prompt, agent, todo_id, isolation } => self
                                .run_task(
                                    session,
                                    cwd,
                                    subagent::RunSpec {
                                        task: &id,
                                        description,
                                        agent: agent.as_deref(),
                                        prompt,
                                        context: None,
                                        todo_id: todo_id.as_deref(),
                                        workspace: match isolation {
                                            Some(subagent::Isolation::Worktree) => {
                                                subagent::WorkspaceRequest::New
                                            }
                                            None => subagent::WorkspaceRequest::Shared,
                                        },
                                    },
                                    flag,
                                ),
                            Action::TaskStatus { child } => {
                                self.run_task_status(session, child.as_deref())
                            }
                            Action::TaskSend { child, prompt } => {
                                self.run_task_send(session, child, prompt, flag)
                            }
                            Action::TaskClose { child } => self.run_task_close(session, child),
                            Action::Browser(cmd) => {
                                self.run_browser_tool(session, &id, &title, cmd, &stopped)
                            }
                            Action::PluginManage { op } => self.run_plugin_manage(op),
                            _ => self.run_checkpointed(
                                session,
                                &id,
                                &action,
                                &stopped,
                                keep.as_ref(),
                                baseline,
                            ),
                        }
                    }
                    Verdict::Deny(reason) => ToolOutput::fail(reason, "已拒绝"),
                    Verdict::AutoDeny { reason, summary } => ToolOutput::fail(reason, summary),
                }
            }
        };
        // 「执行工具后」钩子：退出码 2 的原因追加到结果里给模型看
        if output.ok && !stopped() {
            let response = json!({"content": output.content});
            if let (_, Some(feedback)) = self.run_hooks(
                session,
                cwd,
                HookEvent::PostToolUse,
                Some(&call.function.name),
                hook_input(Some(("tool_response", response))),
            ) {
                output.content.push_str(&format!("\n\nPlugin hook feedback: {feedback}"));
            }
        }
        if !stopped() {
            let status = if output.ok && matches!(call.function.name.as_str(), subagent::TASK) {
                "in_progress"
            } else if output.ok {
                "completed"
            } else {
                "failed"
            };
            self.emit(
                Some(session),
                KernelEvent::ToolCallUpdated {
                    id: id.clone(),
                    title: None,
                    status: Some(status.into()),
                    raw_output: Some(output.summary.clone()),
                    output: Some(claudesktop_core::output_preview(&output.content)),
                },
            );
            // 工具带回来的图片：界面上在工具行里画缩略图。不进日志（base64 太大）。
            // 发的是**未处理**的那份：要不要真的发给模型由 `run_steps` 按模型 / 协议决定，
            // 界面上总能看到（模型看不了图也能看）
            if !output.images.is_empty() {
                let images = output
                    .images
                    .iter()
                    .map(|image| PromptImage {
                        media_type: image.media_type.clone(),
                        data: image.data.clone(),
                    })
                    .collect();
                self.emit(Some(session), KernelEvent::ToolCallImages { id, images });
            }
        }
        output
    }

    fn child_model(
        models: &super::SessionModels,
        role_model: Option<&str>,
        parent_model: &str,
    ) -> String {
        role_model.or(models.subagent_model.as_deref()).unwrap_or(parent_model).to_owned()
    }

    fn child_thinking(
        models: &super::SessionModels,
        parent_thinking: Option<crate::ThinkingLevel>,
    ) -> Option<crate::ThinkingLevel> {
        models.subagent_thinking.or(parent_thinking)
    }

    /// 子任务后台执行，工具回执带回子会话 ID。
    pub(super) fn run_task(
        &self,
        session: &str,
        cwd: &Path,
        spec: subagent::RunSpec<'_>,
        parent_flag: &Arc<AtomicBool>,
    ) -> ToolOutput {
        let subagent::RunSpec {
            task: call_id,
            description,
            agent,
            prompt,
            context,
            todo_id,
            workspace,
        } = spec;
        let name = agent.unwrap_or(subagent::GENERAL);
        let scope = {
            let sessions = self.sessions.lock().unwrap();
            sessions.get(session).and_then(|s| s.plugins_enabled.clone())
        };
        let agents = self.agents(scope.as_deref());
        let Some(agent) = agents.iter().find(|a| a.name == name).cloned() else {
            let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
            return ToolOutput::fail(
                format!("Unknown subagent_type `{name}`. Available: {}", names.join(", ")),
                "没有这个角色",
            );
        };
        if !matches!(workspace, subagent::WorkspaceRequest::Shared)
            && (self.mode(session) == MODE_PLAN
                || !["write_file", "edit_file", "shell", "shell_background"]
                    .iter()
                    .any(|tool| subagent::allows(&agent, tool)))
        {
            return ToolOutput::fail(
                "Worktree isolation is available for writing tasks outside Plan mode.",
                "当前模式或角色不能创建独立工作树",
            );
        }
        let mut worktree = match subagent::PreparedWorktree::prepare(workspace, cwd) {
            Ok(worktree) => worktree,
            Err(message) => return ToolOutput::fail(message, "准备子任务工作树失败"),
        };
        let child = format!("{session}/{call_id}");
        let mut request =
            context.map_or_else(|| prompt.to_owned(), |context| context.follow_up(prompt));
        if let Some(tree) = &worktree {
            request.push_str(&format!(
                "\n\nWork in your Git worktree at {} on branch {}. Its original baseline is commit {}. \
                 Keep all edits, Git operations and build output in this tree. Leave the parent \
                 working directory and its branch untouched, and report the changes for review.",
                tree.path.display(), tree.meta.branch, tree.meta.base,
            ));
            if tree.parent_dirty {
                request.push_str(" The parent's uncommitted files are outside your baseline.");
            }
        }
        let (flag, round) = {
            let _events = self.subagent_events.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            let (state, flag) = {
                let Some(parent) = sessions.get_mut(session) else {
                    return ToolOutput::fail("cancelled", "已中断");
                };
                if parent_flag.load(Ordering::SeqCst)
                    || !parent.turn.as_ref().is_some_and(|turn| Arc::ptr_eq(turn, parent_flag))
                    || parent.kind == SessionKind::Chat
                {
                    return ToolOutput::fail("cancelled", "已中断");
                }
                if let Some(id) = todo_id
                    && !parent.todos.iter().any(|entry| entry.id.as_deref() == Some(id))
                {
                    return ToolOutput::fail(
                        format!(
                            "No todo with ID `{id}` in the current list. Set it with todo_write first."
                        ),
                        "找不到对应待办",
                    );
                }
                // 配额就在插会话的这把锁里查：同一轮并行的 `task` 不会一起挤过
                if parent.subagents.contains_key(call_id) {
                    return ToolOutput::fail("This task ID already exists.", "子任务 ID 已存在");
                }
                if let Some(tree) = &worktree
                    && parent.subagents.values().any(|run| {
                        run.running
                            && run.worktree.as_ref().is_some_and(|(path, _)| path == &tree.path)
                    })
                {
                    return ToolOutput::fail(
                        "A subagent is already using this worktree.",
                        "该工作树正在使用",
                    );
                }
                let active =
                    parent.subagents.values().filter(|run| run.running && !run.closed).count();
                let limit = self.subagent_concurrency.load(Ordering::Relaxed);
                if active >= limit {
                    return ToolOutput::fail(
                        format!(
                            "Already {active} subagents are running (limit {limit}). Wait for \
                             one to finish, close one with task_close, or do this yourself."
                        ),
                        "同时运行的子会话已达上限",
                    );
                }
                let flag = Arc::new(AtomicBool::new(false));
                let state = SessionState {
                    cwd: worktree
                        .as_ref()
                        .map_or_else(|| parent.cwd.clone(), |tree| tree.path.clone()),
                    // 跟着主会话走：`chat_web_of` / `is_chat` 按子会话自己的 ID 查这两项
                    // （聊天里没有 task 工具，目前开不出聊天的子会话，免得以后漏掉）
                    kind: parent.kind,
                    web: parent.web,
                    has_browser: false,
                    // 角色写了模型 → 设置里的子任务模型 → 跟主会话
                    models: parent.models.clone(),
                    model: Self::child_model(&parent.models, agent.model.as_deref(), &parent.model),
                    // 子任务跟设置的子任务思考强度走，未配置时跟随主会话
                    thinking: Self::child_thinking(&parent.models, parent.thinking),
                    history: vec![ChatMessage::new("user", request)],
                    history_storage: HistoryStorage::Resident,
                    history_generation: 0,
                    history_io: Arc::new(Mutex::new(())),
                    history_activity: 0,
                    mode: parent.mode.clone(),
                    restored: false,
                    instructions: parent.instructions.clone(),
                    skills: parent.skills.clone(),
                    started: true,
                    summary: None,
                    measured: None,
                    tools_tokens: 0,
                    turn: Some(flag.clone()),
                    waiting_goal: None,
                    active_goal: None,
                    goal_progress: None,
                    goal_evidence: Default::default(),
                    accepts_subagent_input: true,
                    turns: parent.turns,
                    agent: Some(agent.clone()),
                    subagents: HashMap::new(),
                    pending_subagents: Vec::new(),
                    // 项目级停用的 MCP 服务器子会话照样停用
                    mcp_disabled: parent.mcp_disabled.clone(),
                    plugins_enabled: parent.plugins_enabled.clone(),
                    // 子会话和主会话看同一份记忆（记不进去：工具不给它）
                    memory_project: parent.memory_project.clone(),
                    memory_global: parent.memory_global.clone(),
                    memory_shown: parent.memory_shown.clone(),
                    memory_used: Vec::new(),
                    // 子会话的分类器判定同样要看用户说过的话
                    user_inputs: parent.user_inputs.clone(),
                    // 子会话没有待办清单
                    todos: Vec::new(),
                    steps_since_todo: 0,
                    // 子会话的工具按角色清单筛（`subagent::allows`），不走 exposure 那一套
                    loaded_tools: Vec::new(),
                    step_seq: parent.step_seq,
                    tool_last_step: parent.tool_last_step.clone(),
                    pending_steer: Default::default(),
                };
                (state, flag)
            };
            let model = state.model.clone();
            let child_cwd = state.cwd.clone();
            let mut run = subagent::RunRecord::new(agent.name.clone(), prompt.to_owned());
            run.description = if description.is_empty() {
                subagent::summary(prompt)
            } else {
                description.to_owned()
            };
            run.todo_id = todo_id.map(str::to_owned);
            run.worktree = worktree.as_ref().map(|tree| (tree.path.clone(), tree.meta.clone()));
            let round = run.manage(child.clone());
            run.origin = Some(parent_flag.clone());
            let parent = sessions.get_mut(session).unwrap();
            parent.subagents.insert(call_id.to_owned(), run);
            parent
                .pending_subagents
                .push(subagent::PendingReport::new(round.clone(), parent_flag.clone()));
            sessions.insert(child.clone(), state);
            drop(sessions);
            self.emit(
                Some(session),
                KernelEvent::SubagentStarted {
                    task: call_id.to_owned(),
                    agent: agent.name.clone(),
                    prompt: prompt.to_owned(),
                    todo_id: todo_id.map(str::to_owned),
                },
            );
            // 一等托管子会话：界面据此建一个只读 Session，父卡片也能跳到它
            self.emit(
                Some(session),
                KernelEvent::ChildSessionCreated {
                    child_session_id: child.clone(),
                    call_id: call_id.to_owned(),
                    title: if description.is_empty() {
                        subagent::summary(prompt)
                    } else {
                        description.to_owned()
                    },
                    agent: agent.name.clone(),
                    prompt: prompt.to_owned(),
                    cwd: child_cwd,
                    model,
                    async_run: true,
                    worktree: worktree.as_ref().map(|tree| tree.meta.clone()),
                },
            );
            (flag, round)
        };
        self.track_goal_child(session, parent_flag, call_id);
        // 立刻把子会话 ID 交回主会话，线程跑完自己发终态。
        {
            let Some(inner) = self.me() else {
                return ToolOutput::fail("cancelled", "已中断");
            };
            let (parent, child_id, call) = (session.to_owned(), child.clone(), call_id.to_owned());
            let worker_flag = flag.clone();
            let spawned =
                std::thread::Builder::new().name("builtin-child".into()).spawn(move || {
                    inner.run_child_turn(&parent, &child_id, &call, &worker_flag, None);
                });
            match spawned {
                Ok(_) => {
                    self.ensure_task_controls_loaded(session);
                    let mut content = format!("Started subagent `{child}` in the background. ");
                    if let Some(tree) = &mut worktree {
                        tree.keep();
                        content.push_str(&format!(
                            "Worktree: {} (branch {}, base {}). ",
                            tree.path.display(),
                            tree.meta.branch,
                            tree.meta.base,
                        ));
                        if tree.parent_dirty {
                            content.push_str("Parent uncommitted changes remain in the parent. ");
                        }
                    }
                    ToolOutput::ok(
                        content
                            + "Its report will be delivered to this conversation automatically when it finishes. \
                               Use `task_status` if you need live progress, `task_send` to steer or continue it, \
                               or `task_close` to stop it.",
                        "已派出（后台）",
                    )
                }
                Err(err) => {
                    // 线程没起来：子会话状态和运行记录一起撤掉，否则配额白扣一个名额
                    let _events = self.subagent_events.lock().unwrap();
                    let mut sessions = self.sessions.lock().unwrap();
                    if flag.load(Ordering::SeqCst) {
                        return ToolOutput::fail("cancelled", "已中断");
                    }
                    sessions.remove(&child);
                    round.complete("spawn_failed".into(), None);
                    if let Some(parent) = sessions.get_mut(session) {
                        parent.pending_subagents.retain(|item| !item.is_round(&round));
                        if let Some(run) = parent.subagents.get_mut(call_id) {
                            run.running = false;
                            run.closed = true;
                            run.finished = true;
                            run.reason = "spawn_failed".into();
                            run.mark_ended();
                        }
                    }
                    drop(sessions);
                    // `ChildSessionCreated` 已经发过：桌面端建了只读会话，补一份终态把它收掉，
                    // 否则那张子会话卡片会永远停在「运行中」并把父会话休眠也锁住
                    self.emit(
                        Some(session),
                        KernelEvent::ChildSessionClosed {
                            child_session_id: child.clone(),
                            call_id: call_id.to_owned(),
                            outcome: SubagentOutcome::Failed,
                            reason: "spawn_failed".into(),
                            report: None,
                            input_tokens: 0,
                            output_tokens: 0,
                            reasoning_tokens: 0,
                        },
                    );
                    ToolOutput::fail(format!("Could not start the subagent: {err}"), "起子会话失败")
                }
            }
        }
    }

    /// 跑完子会话的一轮并按终态收尾。
    fn run_child_turn(
        &self,
        parent: &str,
        child: &str,
        call_id: &str,
        flag: &Arc<AtomicBool>,
        follow_up: Option<String>,
    ) {
        if let Some(prompt) = follow_up {
            let worktree = self
                .sessions
                .lock()
                .unwrap()
                .get(parent)
                .and_then(|state| state.subagents.get(call_id))
                .and_then(|run| run.worktree.clone());
            if let Some((path, meta)) = worktree
                && let Err(message) = subagent::PreparedWorktree::verify(&path, &meta)
            {
                self.finish_child(parent, child, call_id, flag, Steps::Failed(message));
                return;
            }
            if let Err(err) = self.wake_history(child) {
                self.finish_child(parent, child, call_id, flag, Steps::Failed(err.to_string()));
                return;
            }
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(child) else { return };
            if !state.turn.as_ref().is_some_and(|turn| Arc::ptr_eq(turn, flag)) {
                return;
            }
            state.history.push(ChatMessage::new("user", prompt));
        }
        let result = run_steps(self, child, flag);
        self.finish_child(parent, child, call_id, flag, result);
    }

    /// 子会话一轮结束时记终态，并留在空闲态等新的指令。
    fn finish_child(
        &self,
        session: &str,
        child: &str,
        call_id: &str,
        flag: &Arc<AtomicBool>,
        result: Steps,
    ) {
        let (cwd, agent_name) = {
            let sessions = self.sessions.lock().unwrap();
            let parent = sessions.get(session);
            let cwd = sessions.get(child).or(parent).map(|s| s.cwd.clone()).unwrap_or_default();
            let agent = parent
                .and_then(|p| p.subagents.get(call_id))
                .map(|run| run.agent.clone())
                .unwrap_or_default();
            (cwd, agent)
        };
        let (mut outcome, mut reason, mut report) = match result {
            Steps::Stopped => (SubagentOutcome::Cancelled, "cancelled".into(), None),
            Steps::Failed(message) => (SubagentOutcome::Failed, message, None),
            Steps::Done { stop, reply } => match (stop.as_str(), reply.trim().is_empty()) {
                ("end_turn", false) => (SubagentOutcome::Completed, stop, Some(reply)),
                ("end_turn", true) => (SubagentOutcome::Failed, "no_final_report".into(), None),
                ("max_tokens", _) => {
                    (SubagentOutcome::Failed, stop, (!reply.trim().is_empty()).then_some(reply))
                }
                ("max_turn_requests", _) => (SubagentOutcome::Failed, stop, None),
                ("cancelled", _) => (SubagentOutcome::Cancelled, stop, None),
                _ => (SubagentOutcome::Failed, stop, (!reply.trim().is_empty()).then_some(reply)),
            },
        };
        if !flag.load(Ordering::SeqCst) && outcome != SubagentOutcome::Cancelled {
            self.run_hooks(
                session,
                &cwd,
                HookEvent::SubagentStop,
                None,
                json!({"subagent_type": agent_name, "stop_reason": reason}),
            );
        }
        let pending = {
            let _events = self.subagent_events.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(child) else { return };
            if !state.turn.as_ref().is_some_and(|turn| Arc::ptr_eq(turn, flag)) {
                return;
            }
            let pending = state.pending_steer.drain(..).count();
            state.turn = None;
            state.accepts_subagent_input = false;
            if flag.load(Ordering::SeqCst) {
                (outcome, reason, report) = (SubagentOutcome::Cancelled, "cancelled".into(), None);
            }
            let Some(run) =
                sessions.get_mut(session).and_then(|state| state.subagents.get_mut(call_id))
            else {
                return;
            };
            if !std::mem::replace(&mut run.running, false) {
                return;
            }
            run.finished = true;
            run.reason.clone_from(&reason);
            run.mark_ended();
            let round = run.round.clone();
            let (input_tokens, output_tokens, reasoning_tokens) =
                (run.input_tokens, run.output_tokens, run.reasoning_tokens);
            drop(sessions);
            self.emit(
                Some(session),
                KernelEvent::SubagentFinished {
                    task: call_id.to_owned(),
                    outcome,
                    reason: reason.clone(),
                    report: report.clone(),
                    input_tokens,
                    output_tokens,
                    reasoning_tokens,
                },
            );
            self.emit(
                Some(session),
                KernelEvent::ChildSessionClosed {
                    child_session_id: child.to_owned(),
                    call_id: call_id.to_owned(),
                    outcome,
                    reason: reason.clone(),
                    report: report.clone(),
                    input_tokens,
                    output_tokens,
                    reasoning_tokens,
                },
            );
            if outcome != SubagentOutcome::Completed {
                bgtasks::stop_session(self.kernel_id, child);
            }
            if let Some(round) = round {
                round.complete(reason, report);
            }
            pending
        };
        self.notify_subagent_ready(session);
        if pending != 0 && outcome != SubagentOutcome::Cancelled {
            self.emit(
                Some(session),
                KernelEvent::Notice(format!("子任务已结束，{pending} 条追加指令未送达。")),
            );
        }
        // 先交报告，再卸载空闲的完整上下文。续发已经占用该会话时，休眠会跳过。
        if let Err(err) = self.hibernate_history(child) {
            eprintln!("[perf] child_history_hibernate error={err}");
        }
    }

    /// 子会话 ID 允许写全（`父会话/调用`）或只写调用 ID。
    fn child_id(session: &str, arg: &str) -> String {
        if arg.contains('/') { arg.to_owned() } else { format!("{session}/{arg}") }
    }

    /// 校验子会话属于这个父会话，返回（完整 ID, 调用 ID）。
    fn own_child(session: &str, arg: &str) -> Result<(String, String), String> {
        let child = Self::child_id(session, arg);
        match subagent::split_id(&child) {
            Some((owner, call)) if owner == session && !call.is_empty() => {
                Ok((child.to_owned(), call.to_owned()))
            }
            _ => Err(format!("`{arg}` is not a subagent of this conversation")),
        }
    }

    /// 派发 `task` 后顺手把 `task_status` / `task_send` / `task_close` 放进已加载工具，
    /// 下一步请求即可直接查询、插话纠偏或停止子会话。
    fn ensure_task_controls_loaded(&self, session: &str) {
        let names = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(session) else { return };
            let previous_count = state.loaded_tools.len();
            state.step_seq += 1;
            let step = state.step_seq;
            for name in [subagent::TASK_STATUS, subagent::TASK_SEND, subagent::TASK_CLOSE] {
                if !state.loaded_tools.iter().any(|loaded| loaded == name) {
                    state.loaded_tools.push(name.to_owned());
                }
                state.tool_last_step.insert(name.to_owned(), step);
            }
            (state.loaded_tools.len() != previous_count).then(|| state.loaded_tools.clone())
        };
        if let Some(names) = names {
            self.emit(Some(session), KernelEvent::ToolsLoaded { names });
        }
    }

    fn subagent_status_entry(
        session: &str,
        call: &str,
        run: &subagent::RunRecord,
        parent: &SessionState,
        sessions: &HashMap<String, SessionState>,
        detailed: bool,
    ) -> (&'static str, Value) {
        let full_child_id = if run.child_id.is_empty() {
            format!("{session}/{call}")
        } else {
            run.child_id.clone()
        };
        let child_state = sessions.get(&full_child_id);
        let state = if run.running && run.waiting_permission.is_some() {
            "waiting_permission"
        } else if run.running {
            "running"
        } else if run.closed {
            "closed"
        } else if child_state.is_some() {
            "idle"
        } else {
            "not_live"
        };
        let description = if run.description.is_empty() {
            subagent::summary(&run.prompt)
        } else {
            run.description.clone()
        };
        let elapsed_secs = if run.running {
            run.started_at.map(|t| t.elapsed().as_secs())
        } else {
            run.started_at
                .zip(run.finished_at)
                .map(|(started, finished)| finished.saturating_duration_since(started).as_secs())
        };
        let idle_secs = run
            .running
            .then(|| run.last_activity_at.or(run.started_at).map(|t| t.elapsed().as_secs()))
            .flatten();
        let pending_steer = child_state.map_or(0, |s| s.pending_steer.len());
        let report_pending = run
            .round
            .as_ref()
            .is_some_and(|round| parent.pending_subagents.iter().any(|item| item.is_round(round)));
        let can_send = !run.closed
            && if run.running {
                child_state.is_some_and(|s| {
                    s.accepts_subagent_input
                        && s.turn.as_ref().is_some_and(|flag| !flag.load(Ordering::SeqCst))
                })
            } else {
                child_state.is_some()
            };
        let can_close = !run.closed && (run.running || child_state.is_some());
        let reason = if run.reason.is_empty() && state == "not_live" && !run.finished {
            "not_live_after_restart"
        } else {
            run.reason.as_str()
        };
        let mut entry = json!({
            "child_id": full_child_id,
            "call_id": call,
            "description": description,
            "agent": run.agent,
            "state": state,
            "elapsed_secs": elapsed_secs,
            "idle_secs": idle_secs,
            "steps": run.steps,
            "tool_calls": run.tool_calls,
            "current_activity": run.current_activity(),
            "waiting_permission": run.waiting_permission.as_ref().map(|(_, title)| title),
            "retrying": run.retrying,
            "pending_steer": pending_steer,
            "report_pending": report_pending,
            "can_send": can_send,
            "can_close": can_close,
            "reason": (!reason.is_empty()).then_some(reason),
            "todo_id": run.todo_id,
            "worktree": run.worktree.as_ref().map(|(path, meta)| json!({
                "path": path,
                "branch": meta.branch,
            })),
            "tokens": {
                "input": run.input_tokens,
                "output": run.output_tokens,
                "reasoning": run.reasoning_tokens,
            },
        });
        if detailed {
            let map = entry.as_object_mut().unwrap();
            map.insert(
                "recent_activity".into(),
                json!(run.recent_activity.iter().cloned().collect::<Vec<_>>()),
            );
            map.insert("instructions".into(), json!(run.instructions));
            if run.running && !run.live_text.is_empty() {
                map.insert("latest_output_tail".into(), json!(run.live_text));
            }
            if !run.running
                && let Some(report) = run.report()
            {
                const REPORT_MAX_CHARS: usize = 4_000;
                let total = report.chars().count();
                let value = if total > REPORT_MAX_CHARS {
                    format!(
                        "{}\n\n[truncated; total {total} chars]",
                        report.chars().take(REPORT_MAX_CHARS).collect::<String>()
                    )
                } else {
                    report.to_owned()
                };
                map.insert("report".into(), json!(value));
            }
        }
        (state, entry)
    }

    /// `task_status`：查询本会话全部子任务摘要或单个子任务详情。
    fn run_task_status(&self, session: &str, child_arg: Option<&str>) -> ToolOutput {
        let sessions = self.sessions.lock().unwrap();
        let Some(parent) = sessions.get(session) else {
            return ToolOutput::fail("Session is gone.", "会话已结束");
        };
        if let Some(arg) = child_arg {
            let (_, call) = match Self::own_child(session, arg) {
                Ok(found) => found,
                Err(message) => return ToolOutput::fail(message, "没有这个子会话"),
            };
            let Some(run) = parent.subagents.get(&call) else {
                return ToolOutput::fail(
                    format!("No subagent `{arg}` in this conversation."),
                    "没有这个子会话",
                );
            };
            let (state, entry) =
                Self::subagent_status_entry(session, &call, run, parent, &sessions, true);
            return ToolOutput::ok(entry.to_string(), format!("{call}：{state}"));
        }
        if parent.subagents.is_empty() {
            return ToolOutput::ok("No subagents in this conversation.", "暂无子任务");
        }
        let limit = self.subagent_concurrency.load(Ordering::Relaxed);
        let running_count =
            parent.subagents.values().filter(|run| run.running && !run.closed).count();
        let mut rows: Vec<_> = parent
            .subagents
            .iter()
            .map(|(call, run)| {
                let tier = if run.running {
                    0u8
                } else if !run.closed && sessions.contains_key(&run.child_id) {
                    1u8
                } else {
                    2u8
                };
                let started = run.started_at;
                let (_, entry) =
                    Self::subagent_status_entry(session, call, run, parent, &sessions, false);
                (tier, std::cmp::Reverse(started), call.clone(), entry)
            })
            .collect();
        rows.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
        let entries: Vec<_> = rows.into_iter().map(|(_, _, _, entry)| entry).collect();
        let data = json!({
            "running_count": running_count,
            "concurrency_limit": limit,
            "subagents": entries,
        });
        ToolOutput::ok(
            data.to_string(),
            format!("{} 个子任务（{running_count} 个运行中）", parent.subagents.len()),
        )
    }

    /// `task_send`：向运行中的子会话插话纠偏，或向空闲的托管子会话续发新一轮。
    fn run_task_send(
        &self,
        session: &str,
        child_arg: &str,
        prompt: &str,
        parent_flag: &Arc<AtomicBool>,
    ) -> ToolOutput {
        // 父轮已经停下 / 被取消：别再续发（否则 Prompted 会和取消的 Closed 抢先后）
        if parent_flag.load(Ordering::SeqCst) {
            return ToolOutput::fail("cancelled", "已中断");
        }
        let (child, call) = match Self::own_child(session, child_arg) {
            Ok(found) => found,
            Err(message) => return ToolOutput::fail(message, "没有这个子会话"),
        };
        let (flag, round) = {
            // 和终态事件共用 `subagent_events` 锁：续发（写 running + 发 Prompted）与
            // 取消 / 关闭（发 Closed）互斥，桌面不会先收到 Closed 再收到 Prompted 卡住
            let _events = self.subagent_events.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            if parent_flag.load(Ordering::SeqCst) {
                return ToolOutput::fail("cancelled", "已中断");
            }
            match sessions.get(session).and_then(|parent| parent.subagents.get(&call)) {
                None => {
                    return ToolOutput::fail(
                        format!("No subagent `{child_arg}` in this conversation."),
                        "没有这个子会话",
                    );
                }
                Some(run) if run.closed => {
                    return ToolOutput::fail(
                        format!(
                            "Subagent `{child}` is closed. Start a new one with task; its old report \
                             is still in the conversation."
                        ),
                        "子会话已关闭",
                    );
                }
                Some(run) if run.running => {
                    let Some(state) = sessions.get_mut(&child) else {
                        return ToolOutput::fail(
                            format!("Subagent `{child}` is not live in this process."),
                            "子会话未运行",
                        );
                    };
                    if !state.accepts_subagent_input
                        || state.turn.as_ref().is_none_or(|flag| flag.load(Ordering::SeqCst))
                    {
                        return ToolOutput::fail(
                            format!(
                                "Subagent `{child}` is finishing its current round and cannot accept \
                                 mid-run instructions right now. Wait for its report or inspect it with task_status."
                            ),
                            "子会话正在收尾",
                        );
                    }
                    state.pending_steer.push_back(claudesktop_core::UserPrompt::text(prompt));
                    let queued = state.pending_steer.len();
                    let parent = sessions.get_mut(session).unwrap();
                    let run = parent.subagents.get_mut(&call).unwrap();
                    run.origin = Some(parent_flag.clone());
                    if let Some(round) = run.round.clone() {
                        if let Some(existing) =
                            parent.pending_subagents.iter_mut().find(|item| item.is_round(&round))
                        {
                            existing.set_origin(parent_flag.clone());
                        } else {
                            parent
                                .pending_subagents
                                .push(subagent::PendingReport::new(round, parent_flag.clone()));
                        }
                    }
                    drop(sessions);
                    drop(_events);
                    self.track_goal_child(session, parent_flag, &call);
                    return ToolOutput::ok(
                        format!(
                            "Queued mid-run instruction for running subagent `{child}` (pending steers: {queued}). \
                             It will be injected before the subagent's next model step. \
                             Note: if the subagent is blocked inside a long tool call or permission prompt, \
                             check with `task_status` or stop it with `task_close`."
                        ),
                        "已向运行中子会话排队插话",
                    );
                }
                Some(run) => {
                    if let Some((root, _)) = &run.worktree
                        && sessions[session].subagents.values().any(|other| {
                            other.running
                                && other.worktree.as_ref().is_some_and(|(path, _)| path == root)
                        })
                    {
                        return ToolOutput::fail(
                            "A subagent is already using this worktree.",
                            "该工作树正在使用",
                        );
                    }
                }
            }
            // 续发也要占一个「同时运行」的名额
            let active = sessions
                .get(session)
                .map(|parent| {
                    parent.subagents.values().filter(|run| run.running && !run.closed).count()
                })
                .unwrap_or(0);
            let limit = self.subagent_concurrency.load(Ordering::Relaxed);
            if active >= limit {
                return ToolOutput::fail(
                    format!(
                        "Already {active} subagents are running (limit {limit}). Wait for one \
                         to finish first."
                    ),
                    "同时运行的子会话已达上限",
                );
            }
            let parent_model = sessions[session].model.clone();
            let parent_thinking = sessions[session].thinking;
            let models = sessions[session].models.clone();
            let Some(state) = sessions.get_mut(&child) else {
                return ToolOutput::fail(
                    format!(
                        "Subagent `{child}` is not live in this process (it may be from an earlier session). \
                         Start a new one with `task`."
                    ),
                    "子会话已不在当前进程中",
                );
            };
            state.models = models;
            let model = Self::child_model(
                &state.models,
                state.agent.as_ref().and_then(|agent| agent.model.as_deref()),
                &parent_model,
            );
            state.model.clone_from(&model);
            state.thinking = Self::child_thinking(&state.models, parent_thinking);
            let flag = Arc::new(AtomicBool::new(false));
            state.turn = Some(flag.clone());
            state.turns += 1;
            state.accepts_subagent_input = true;
            let parent = sessions.get_mut(session).unwrap();
            let run = parent.subagents.get_mut(&call).unwrap();
            let round = run.manage(child.clone());
            run.report = None;
            run.origin = Some(parent_flag.clone());
            parent
                .pending_subagents
                .push(subagent::PendingReport::new(round.clone(), parent_flag.clone()));
            drop(sessions);
            self.emit(
                Some(session),
                KernelEvent::ChildSessionPrompted {
                    child_session_id: child.clone(),
                    prompt: prompt.to_owned(),
                    model,
                },
            );
            (flag, round)
        };
        self.track_goal_child(session, parent_flag, &call);
        let Some(inner) = self.me() else {
            return ToolOutput::fail("cancelled", "已中断");
        };
        let (parent, child_id, call_id) = (session.to_owned(), child.clone(), call.clone());
        let worker_flag = flag.clone();
        let follow_up = Some(prompt.to_owned());
        match std::thread::Builder::new().name("builtin-child".into()).spawn(move || {
            inner.run_child_turn(&parent, &child_id, &call_id, &worker_flag, follow_up);
        }) {
            Ok(_) => {
                let content = format!("Sent to subagent `{child}` in the background. ");
                ToolOutput::ok(
                    content
                        + "Its report will be delivered to this conversation automatically when it finishes.",
                    "已续发（后台）",
                )
            }
            Err(err) => {
                // 线程没起来：把续发时改过的状态撤回，子会话回到空闲可续发
                let _events = self.subagent_events.lock().unwrap();
                let mut sessions = self.sessions.lock().unwrap();
                if flag.load(Ordering::SeqCst) {
                    return ToolOutput::fail("cancelled", "已中断");
                }
                if let Some(state) = sessions.get_mut(&child) {
                    state.turn = None;
                    state.accepts_subagent_input = false;
                    state.turns = state.turns.saturating_sub(1);
                }
                round.complete("spawn_failed".into(), None);
                let tokens = sessions
                    .get(session)
                    .and_then(|parent| parent.subagents.get(&call))
                    .map(|run| (run.input_tokens, run.output_tokens, run.reasoning_tokens))
                    .unwrap_or((0, 0, 0));
                if let Some(parent) = sessions.get_mut(session) {
                    parent.pending_subagents.retain(|item| !item.is_round(&round));
                    if let Some(run) = parent.subagents.get_mut(&call) {
                        run.running = false;
                        run.finished = true;
                        run.reason = "spawn_failed".into();
                        run.mark_ended();
                    }
                }
                drop(sessions);
                // `ChildSessionPrompted` 已经发过（桌面端标成运行中）：补一份终态让它复位
                let (input_tokens, output_tokens, reasoning_tokens) = tokens;
                self.emit(
                    Some(session),
                    KernelEvent::ChildSessionClosed {
                        child_session_id: child.clone(),
                        call_id: call.clone(),
                        outcome: SubagentOutcome::Failed,
                        reason: "spawn_failed".into(),
                        report: None,
                        input_tokens,
                        output_tokens,
                        reasoning_tokens,
                    },
                );
                ToolOutput::fail(format!("Could not continue the subagent: {err}"), "续发失败")
            }
        }
    }

    /// `task_close`：停掉并释放一个托管子会话（报告留在对话里）。
    fn run_task_close(&self, session: &str, child_arg: &str) -> ToolOutput {
        let (child, call) = match Self::own_child(session, child_arg) {
            Ok(found) => found,
            Err(message) => return ToolOutput::fail(message, "没有这个子会话"),
        };
        let (already, was_running, report, round, tokens) = {
            let _events = self.subagent_events.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            let (already, was_running, report, round, tokens) = {
                let Some(parent) = sessions.get_mut(session) else {
                    return ToolOutput::fail(
                        format!("No subagent `{child_arg}` in this conversation."),
                        "没有这个子会话",
                    );
                };
                let Some(run) = parent.subagents.get_mut(&call) else {
                    return ToolOutput::fail(
                        format!("No subagent `{child_arg}` in this conversation."),
                        "没有这个子会话",
                    );
                };
                let already = run.closed;
                let was_running = std::mem::replace(&mut run.running, false);
                run.closed = true;
                if was_running {
                    run.finished = true;
                    run.reason = "cancelled".into();
                }
                run.mark_ended();
                let round = run.round.clone();
                let res = (
                    already,
                    was_running,
                    run.report().map(str::to_owned),
                    round.clone(),
                    (run.input_tokens, run.output_tokens, run.reasoning_tokens),
                );
                if let Some(round) = &round {
                    parent.pending_subagents.retain(|item| !item.is_round(round));
                }
                res
            };
            // 还在跑：先让子线程退场，再把会话状态收掉（终态事件只由这里发一次）
            if let Some(flag) = sessions.get(&child).and_then(|state| state.turn.clone()) {
                flag.store(true, Ordering::SeqCst);
            }
            drop(sessions);
            self.close_history(&child);
            (already, was_running, report, round, tokens)
        };
        bgtasks::stop_session(self.kernel_id, &child);
        // 已经正常结束、处于空闲的子会话：只释放，不改写它的终态（报告和卡片保持原样）
        if was_running {
            let (input_tokens, output_tokens, reasoning_tokens) = tokens;
            self.emit(
                Some(session),
                KernelEvent::SubagentFinished {
                    task: call.clone(),
                    outcome: SubagentOutcome::Cancelled,
                    reason: "closed".into(),
                    report: report.clone(),
                    input_tokens,
                    output_tokens,
                    reasoning_tokens,
                },
            );
            self.emit(
                Some(session),
                KernelEvent::ChildSessionClosed {
                    child_session_id: child.clone(),
                    call_id: call,
                    outcome: SubagentOutcome::Cancelled,
                    reason: "closed".into(),
                    report,
                    input_tokens,
                    output_tokens,
                    reasoning_tokens,
                },
            );
            if let Some(round) = round {
                round.complete("closed".into(), None);
            }
        }
        if already {
            ToolOutput::ok(format!("`{child}` was already closed."), "子会话已关闭")
        } else {
            ToolOutput::ok(
                format!("Closed `{child}`. Its report stays in this conversation."),
                "已关闭子会话",
            )
        }
    }

    /// 转发内置浏览器操作到桌面端；若期间用户点「接管」，挂起当前工具调用直到用户「交还 Agent」或「停止」。
    fn run_browser_tool(
        &self,
        session: &str,
        call_id: &str,
        title: &str,
        cmd: &claudesktop_core::browser::BrowserCommand,
        stopped: &dyn Fn() -> bool,
    ) -> ToolOutput {
        use claudesktop_core::browser::{BrowserResponse, BrowserTakeoverResolution};
        let Some(driver) = &self.browser else {
            return ToolOutput::fail(
                "The built-in browser is not available in this environment.",
                "内置浏览器不可用",
            );
        };
        let response = driver.execute(session, title, cmd.clone(), stopped);
        if matches!(response, BrowserResponse::TakenOver) {
            if stopped() {
                return ToolOutput::fail("cancelled", "已中断");
            }
            self.emit(
                Some(session),
                KernelEvent::ToolCallProgress {
                    id: call_id.to_string(),
                    output: "你已接管浏览器，操作完成后可点「交还 Agent」继续…".into(),
                },
            );
            return match driver.wait_takeover(session, stopped) {
                BrowserTakeoverResolution::HandBack { url, title: page_title, note } => {
                    let mut text = format!(
                        "The user took over the built-in browser during `{title}` and has now \
                         handed control back to you.\nCurrent page: {page_title} ({url})"
                    );
                    if let Some(note) = note.filter(|n| !n.trim().is_empty()) {
                        text.push_str(&format!("\nUser note: {note}"));
                    }
                    text.push_str(
                        "\nTake a fresh `browser_snapshot` or `browser_screenshot` to inspect \
                         the updated page state before continuing.",
                    );
                    ToolOutput::ok(text, "用户接管后已交还")
                }
                BrowserTakeoverResolution::Stop => ToolOutput::fail_stop(
                    "The user took over the browser and stopped this turn. Wait for their next message.",
                    "用户接管并停止",
                ),
            };
        }
        match response {
            BrowserResponse::Ok { text, url, title: page_title, image } => {
                let summary = if !page_title.trim().is_empty() {
                    page_title
                } else if !url.trim().is_empty() {
                    url
                } else {
                    "已完成".into()
                };
                if let Some(img) = image {
                    ToolOutput::ok_with_images(
                        text,
                        summary,
                        vec![tools::OutputImage { media_type: img.media_type, data: img.data }],
                    )
                } else {
                    ToolOutput::ok(text, summary)
                }
            }
            BrowserResponse::Err(err) => ToolOutput::fail(err, "浏览器操作失败"),
            BrowserResponse::TakenOver => unreachable!(),
        }
    }
}
