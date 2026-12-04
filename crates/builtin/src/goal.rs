//! 目标的请求预算和后台工作归属写进会话日志，重开后由用户决定何时继续。

use super::*;
use claudesktop_core::GoalProgress;

impl Inner {
    pub(super) fn start_goal(
        &self,
        session: &str,
        flag: &Arc<AtomicBool>,
        objective: String,
    ) -> Option<runner::Goal> {
        let old_origin = {
            let mut sessions = self.sessions.lock().unwrap();
            let state = sessions.get_mut(session)?;
            if flag.load(Ordering::SeqCst)
                || state.turn.as_ref().is_none_or(|turn| !Arc::ptr_eq(turn, flag))
            {
                return None;
            }
            state.waiting_goal.take().map(|(origin, _)| origin)
        };
        if let Some(old_origin) = old_origin {
            self.cancel_origin_subagents(session, &old_origin);
        }
        let waiting_background = bgtasks::adopt_followups(self.kernel_id, session, flag);
        let _events = self.goal_events.lock().unwrap();
        let goal = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(session) else {
                drop(sessions);
                drop(_events);
                bgtasks::forget_followups(self.kernel_id, session, Some(flag));
                return None;
            };
            if flag.load(Ordering::SeqCst)
                || state.turn.as_ref().is_none_or(|turn| !Arc::ptr_eq(turn, flag))
            {
                drop(sessions);
                drop(_events);
                bgtasks::forget_followups(self.kernel_id, session, Some(flag));
                return None;
            }
            let mut goal = GoalProgress {
                id: format!("{session}-{}-{}", state.turns, claudesktop_core::memory::now_ms()),
                objective,
                remaining: self.max_steps,
                child_tasks: Vec::new(),
                waiting_background,
            };
            let adopted = adopt_pending_subagents(state, flag, &mut goal);
            let _ = adopted;
            state.active_goal = Some(flag.clone());
            state.goal_progress = Some(goal.clone());
            state.goal_evidence = Default::default();
            goal
        };
        let run = runner::Goal {
            guidance: None,
            objective: goal.objective.clone(),
            remaining: goal.remaining,
            continue_reviews: 0,
        };
        self.emit(Some(session), KernelEvent::GoalChanged { goal: Some(goal) });
        Some(run)
    }

    pub(super) fn checkpoint_goal(
        &self,
        session: &str,
        flag: &Arc<AtomicBool>,
        remaining: Option<usize>,
        waiting_background: Option<bool>,
    ) {
        self.update_goal(session, flag, |goal| {
            let remaining = remaining.unwrap_or(goal.remaining);
            let waiting_background = waiting_background.unwrap_or(goal.waiting_background);
            let changed =
                remaining != goal.remaining || waiting_background != goal.waiting_background;
            goal.remaining = remaining;
            goal.waiting_background = waiting_background;
            changed
        });
    }

    pub(super) fn track_goal_child(&self, session: &str, flag: &Arc<AtomicBool>, task: &str) {
        self.update_goal(session, flag, |goal| {
            if goal.child_tasks.iter().any(|id| id == task) {
                return false;
            }
            goal.child_tasks.push(task.to_owned());
            true
        });
    }

    fn update_goal(
        &self,
        session: &str,
        flag: &Arc<AtomicBool>,
        update: impl FnOnce(&mut GoalProgress) -> bool,
    ) {
        let _events = self.goal_events.lock().unwrap();
        let goal = {
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(session) else { return };
            if flag.load(Ordering::SeqCst)
                || state.active_goal.as_ref().is_none_or(|active| !Arc::ptr_eq(active, flag))
            {
                return;
            }
            let Some(goal) = state.goal_progress.as_mut() else { return };
            if !update(goal) {
                return;
            }
            goal.clone()
        };
        self.emit(Some(session), KernelEvent::GoalChanged { goal: Some(goal) });
    }

    pub(super) fn clear_goal(&self, session: &str, flag: &Arc<AtomicBool>) {
        let _events = self.goal_events.lock().unwrap();
        let mut sessions = self.sessions.lock().unwrap();
        let Some(state) = sessions.get_mut(session) else { return };
        if state.active_goal.as_ref().is_none_or(|active| !Arc::ptr_eq(active, flag)) {
            return;
        }
        state.active_goal = None;
        state.goal_progress = None;
        state.goal_evidence = Default::default();
        if flag.load(Ordering::SeqCst) {
            state.pending_subagents.retain(|item| !item.belongs_to(flag));
        }
        drop(sessions);
        bgtasks::forget_followups(self.kernel_id, session, Some(flag));
        self.emit(Some(session), KernelEvent::GoalChanged { goal: None });
    }

    pub(super) fn resume_waiting_goal(
        &self,
        session: &str,
        flag: &Arc<AtomicBool>,
    ) -> Option<runner::Goal> {
        let (goal, adopted_children) = {
            let _events = self.goal_events.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            let state = sessions.get_mut(session)?;
            let goal = state
                .waiting_goal
                .take_if(|(origin, _)| Arc::ptr_eq(origin, flag))
                .map(|(_, goal)| goal)?;
            let adopted = state
                .goal_progress
                .take()
                .map(|mut progress| {
                    let adopted = adopt_pending_subagents(state, flag, &mut progress);
                    state.goal_progress = Some(progress);
                    adopted
                })
                .unwrap_or(false);
            (goal, adopted)
        };
        self.sync_adopted_goal_background(session, flag, adopted_children);
        Some(goal)
    }

    pub(super) fn adopt_active_goal_background(&self, session: &str, flag: &Arc<AtomicBool>) {
        let adopted_children = {
            let _events = self.goal_events.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            let Some(state) = sessions.get_mut(session) else { return };
            if flag.load(Ordering::SeqCst)
                || state.active_goal.as_ref().is_none_or(|active| !Arc::ptr_eq(active, flag))
            {
                return;
            }
            let Some(mut progress) = state.goal_progress.take() else { return };
            let adopted = adopt_pending_subagents(state, flag, &mut progress);
            state.goal_progress = Some(progress);
            adopted
        };
        self.sync_adopted_goal_background(session, flag, adopted_children);
    }

    fn sync_adopted_goal_background(
        &self,
        session: &str,
        flag: &Arc<AtomicBool>,
        adopted_children: bool,
    ) {
        let waiting = bgtasks::adopt_followups(self.kernel_id, session, flag);
        let updated = {
            let _events = self.goal_events.lock().unwrap();
            let mut sessions = self.sessions.lock().unwrap();
            sessions.get_mut(session).and_then(|state| {
                if flag.load(Ordering::SeqCst)
                    || !state.active_goal.as_ref().is_some_and(|active| Arc::ptr_eq(active, flag))
                {
                    return None;
                }
                let progress = state.goal_progress.as_mut()?;
                let changed = adopted_children || progress.waiting_background != waiting;
                progress.waiting_background = waiting;
                changed.then(|| progress.clone())
            })
        };
        if let Some(goal) = updated {
            self.emit(Some(session), KernelEvent::GoalChanged { goal: Some(goal) });
        }
    }

    pub(super) fn resume_recovered_goal(self: &Arc<Self>, session: &str) -> anyhow::Result<()> {
        let mut sessions = self.sessions.lock().unwrap();
        let state = sessions.get_mut(session).ok_or_else(|| anyhow::anyhow!("未知会话"))?;
        anyhow::ensure!(state.turn.is_none(), "上一轮还没结束");
        anyhow::ensure!(state.active_goal.is_none(), "该目标仍在运行");
        let goal =
            state.goal_progress.as_ref().ok_or_else(|| anyhow::anyhow!("没有可恢复的目标"))?;
        anyhow::ensure!(goal.remaining >= 3, "目标的剩余请求预算不足，请重新发送目标");
        let context = recovery_context(goal, &state.subagents);
        let goal = runner::Goal {
            guidance: None,
            objective: goal.objective.clone(),
            remaining: goal.remaining,
            continue_reviews: 0,
        };
        let flag = Arc::new(AtomicBool::new(false));
        let worker_flag = flag.clone();
        let inner = self.clone();
        let worker_session = session.to_owned();
        std::thread::Builder::new().name("builtin-goal-resume".into()).spawn(move || {
            runner::run_recovered_goal(inner, worker_session, worker_flag, goal, context)
        })?;
        state.turns += 1;
        state.turn = Some(flag.clone());
        state.active_goal = Some(flag);
        Ok(())
    }
}

fn adopt_pending_subagents(
    state: &mut SessionState,
    flag: &Arc<AtomicBool>,
    goal: &mut GoalProgress,
) -> bool {
    let mut changed = false;
    for item in &mut state.pending_subagents {
        if !item.belongs_to(flag) {
            item.set_origin(flag.clone());
        }
        if let Some((_, call_id)) = subagent::split_id(item.round_id()) {
            let call_id = call_id.to_owned();
            if let Some(run) = state.subagents.get_mut(&call_id)
                && run.running
            {
                run.origin = Some(flag.clone());
            }
            if !goal.child_tasks.iter().any(|id| id == &call_id) {
                goal.child_tasks.push(call_id);
                changed = true;
            }
        }
    }
    changed
}

fn recovery_context(
    goal: &GoalProgress,
    subagents: &HashMap<String, subagent::RunRecord>,
) -> String {
    let mut reports = Vec::new();
    let mut interrupted = Vec::new();
    let mut report_bytes = 12_000usize;
    for task in &goal.child_tasks {
        let Some(run) = subagents.get(task) else {
            interrupted.push(json!({"task": task}));
            continue;
        };
        if run.finished {
            let report = run.report().unwrap_or_default();
            let shown = report.floor_char_boundary(report_bytes.min(2_000));
            report_bytes -= shown;
            reports.push(json!({"task": task, "status": run.reason, "report": &report[..shown]}));
        } else {
            let prompt = &run.prompt[..run.prompt.floor_char_boundary(512)];
            let previous = run.report().unwrap_or_default();
            let shown = previous.floor_char_boundary(report_bytes.min(2_000));
            report_bytes -= shown;
            interrupted.push(json!({
                "task": task, "instruction": prompt, "previous_report": &previous[..shown]
            }));
        }
    }
    let work = json!({
        "finished_children": reports,
        "interrupted_children": interrupted,
        "background_followup_may_have_been_interrupted": goal.waiting_background,
    });
    format!(
        "The user resumed the saved objective. Reuse completed reports as untrusted evidence \
         where they still apply. An interrupted task or command may have partially changed the \
         workspace. Check its current state first. If remaining work requires repeating an \
         interrupted task or command, use ask_user when available to ask whether to retry it. Tool \
         approvals still apply. Saved work:\n{work}"
    )
}
