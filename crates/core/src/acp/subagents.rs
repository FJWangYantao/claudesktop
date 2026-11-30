//! ACP 子会话的归属、活动状态和会话间消息。

use std::collections::HashMap;

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::schema::v1::{IdleStopReason, StateUpdate, SubagentUpdate};

use crate::{KernelEvent, SubagentActivity, SubagentOutcome};

#[derive(Debug, Clone)]
pub(super) struct Child {
    pub session: String,
    pub root: String,
    pub task: String,
    parent: String,
    cancel: bool,
    activity: SubagentActivity,
}

#[derive(Default)]
pub(super) struct Subagents {
    children: HashMap<String, Child>,
    messages: HashMap<(String, String), (Child, bool)>,
}

impl Subagents {
    pub fn get(&self, session: &str) -> Option<&Child> {
        self.children.get(session)
    }

    pub fn has_running(&self) -> bool {
        self.children.values().any(|child| {
            matches!(child.activity, SubagentActivity::Running | SubagentActivity::RequiresAction)
        })
    }

    pub fn cancel_target(&self, root: &str, task: &str) -> Option<&str> {
        self.children
            .values()
            .find(|child| {
                child.root == root
                    && child.task == task
                    && child.cancel
                    && matches!(
                        child.activity,
                        SubagentActivity::Running | SubagentActivity::RequiresAction
                    )
            })
            .map(|child| child.session.as_str())
    }

    pub fn close(&mut self, root: &str) {
        self.children.retain(|_, child| child.root != root);
        self.messages.retain(|_, (child, _)| child.root != root);
    }

    /// 关联以首次公告为准，后续补丁只更新元信息和活动状态。
    pub fn update(
        &mut self,
        parent: &str,
        update: &SubagentUpdate,
    ) -> Option<(Child, Vec<KernelEvent>)> {
        let session = update.session_id.to_string();
        let root = self.children.get(parent).map_or(parent, |child| child.root.as_str()).to_owned();
        if session == root || session == parent {
            return None;
        }
        let new = !self.children.contains_key(&session);
        let child = self.children.entry(session.clone()).or_insert_with(|| Child {
            task: format!(
                "acp-subagent-{}",
                session.bytes().map(|byte| format!("{byte:02x}")).collect::<String>()
            ),
            session,
            root,
            parent: parent.into(),
            cancel: false,
            activity: SubagentActivity::Unknown,
        });
        if child.parent != parent {
            return None;
        }
        match &update.capabilities {
            MaybeUndefined::Value(capabilities) => child.cancel = capabilities.cancel.is_some(),
            MaybeUndefined::Null => child.cancel = false,
            MaybeUndefined::Undefined => {}
        }
        let title = || {
            format!(
                "Task {}",
                match &update.title {
                    MaybeUndefined::Value(title) if !title.trim().is_empty() => title.as_str(),
                    _ => "子代理",
                }
            )
        };
        let mut events = Vec::new();
        if new {
            events.push(KernelEvent::ToolCallStarted {
                id: child.task.clone(),
                title: title(),
                status: "completed".into(),
                kind: "subagent".into(),
                parent: None,
            });
        } else if !update.title.is_undefined() {
            events.push(KernelEvent::ToolCallUpdated {
                id: child.task.clone(),
                title: Some(title()),
                status: None,
                raw_output: None,
                output: None,
            });
        }
        if new || !update.description.is_undefined() {
            events.push(KernelEvent::SubagentStarted {
                todo_id: None,
                task: child.task.clone(),
                agent: String::new(),
                prompt: match &update.description {
                    MaybeUndefined::Value(description) => description.clone(),
                    _ => String::new(),
                },
            });
        }
        if new || !update.state.is_undefined() {
            let state = match &update.state {
                MaybeUndefined::Value(state) => Some(state),
                _ => None,
            };
            child.activity = match state {
                Some(StateUpdate::Running(_)) => SubagentActivity::Running,
                Some(StateUpdate::RequiresAction(_)) => SubagentActivity::RequiresAction,
                Some(StateUpdate::Idle(_)) => SubagentActivity::Idle,
                _ => SubagentActivity::Unknown,
            };
            events.push(KernelEvent::SubagentActivityChanged {
                task: child.task.clone(),
                activity: child.activity,
            });
            if let Some(StateUpdate::Idle(idle)) = state
                && let Some(stop) = &idle.stop_reason
            {
                let (outcome, reason) = match stop {
                    IdleStopReason::EndTurn => (SubagentOutcome::Completed, "end_turn"),
                    IdleStopReason::Cancelled => (SubagentOutcome::Cancelled, "cancelled"),
                    IdleStopReason::MaxTokens => (SubagentOutcome::Failed, "max_tokens"),
                    IdleStopReason::MaxTurnRequests => {
                        (SubagentOutcome::Failed, "max_turn_requests")
                    }
                    IdleStopReason::Refusal => (SubagentOutcome::Failed, "refusal"),
                    _ => (SubagentOutcome::Failed, "error"),
                };
                events.push(KernelEvent::SubagentFinished {
                    task: child.task.clone(),
                    outcome,
                    reason: reason.into(),
                    report: None,
                    input_tokens: 0,
                    output_tokens: 0,
                    reasoning_tokens: 0,
                });
            }
        }
        Some((child.clone(), events))
    }

    pub fn message_route(
        &mut self,
        session: &str,
        id: &str,
        sender: Option<&str>,
        recipient: Option<&str>,
    ) -> Option<(Child, bool, String)> {
        let key = (session.to_owned(), id.to_owned());
        let known = self.messages.get(&key).cloned();
        let route = match (sender, recipient) {
            (Some(sender), Some(recipient)) => {
                if let Some(child) =
                    self.children.get(recipient).filter(|child| child.parent == sender)
                {
                    Some((child.clone(), true))
                } else {
                    self.children
                        .get(sender)
                        .filter(|child| child.parent == recipient)
                        .map(|child| (child.clone(), false))
                }
            }
            (Some(sender), None) => self.children.get(sender).map(|child| (child.clone(), false)),
            (None, Some(recipient)) => {
                self.children.get(recipient).map(|child| (child.clone(), true))
            }
            _ => None,
        }
        .filter(|(child, _)| child.session == session || child.parent == session)
        .or(known)?;
        self.messages.insert(key, route.clone());
        Some((route.0, route.1, format!("{}:{session}{id}", session.len())))
    }
}
