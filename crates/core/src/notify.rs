//! Pure waiting-transition tracker for "needs you" notifications.
//!
//! Shared by desktop tray and menu-bar front ends (such as `loupe-tray` on Windows).
//! Emits a notice only when an agent *starts* needing the person — suppressing any
//! backlog already waiting on the first snapshot — and carries only the cleaned
//! thread title, never prompts, message text, or tool output.
use crate::{
    integration,
    model::{self, Agent, Snapshot},
    terminal,
};
use std::{cmp::Ordering, collections::BTreeSet};

/// Notification title used across front ends.
pub const NOTIFICATION_TITLE: &str = "Needs you";

/// One agent that just started waiting on the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    /// Stable key used to track whether this thread was already waiting.
    pub key: String,
    /// Thread id for local opening in T3 Code.
    pub thread_id: String,
    /// Remote `(environment_id, thread_id)` when this agent lives on a linked machine.
    pub remote_ref: Option<(String, String)>,
    /// Cleaned title of the thread, with terminal controls stripped; never message text.
    pub thread_title: String,
}

impl Notice {
    /// Build a `t3code://threads/...` link when an environment id is available.
    pub fn link(&self, local_environment: Option<&str>) -> Option<String> {
        if let Some((env, id)) = &self.remote_ref {
            integration::thread_link(env, id)
        } else {
            local_environment.and_then(|env| integration::thread_link(env, &self.thread_id))
        }
    }
}

/// Tracks which threads currently need the person and reports newly-waiting ones.
///
/// The first [`update`](Self::update) establishes the startup baseline and returns no
/// notices. When a poll fails, callers simply skip calling `update` so recovery does
/// not re-notify threads that were already waiting before the transient error.
#[derive(Clone, Debug, Default)]
pub struct NeedsYouTracker {
    waiting: Option<BTreeSet<String>>,
}

impl NeedsYouTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a new snapshot and return notices for threads that just started needing you.
    pub fn update(&mut self, snapshot: &Snapshot) -> Vec<Notice> {
        let mut waiting_agents: Vec<&Agent> = snapshot
            .agents
            .iter()
            .map(AsRef::as_ref)
            .filter(|a| model::needs_you(a))
            .collect();
        // Match status.rs ordering: newest started first, stable tie-break by snapshot order.
        waiting_agents.sort_by(|a, b| {
            started_ms(b)
                .partial_cmp(&started_ms(a))
                .unwrap_or(Ordering::Equal)
        });

        let mut current = BTreeSet::new();
        let mut notices = Vec::new();
        for agent in waiting_agents {
            let key = notice_key(agent);
            if !current.insert(key.clone()) {
                continue;
            }
            if self
                .waiting
                .as_ref()
                .is_some_and(|previous| !previous.contains(&key))
            {
                notices.push(notice_for(agent, key));
            }
        }
        self.waiting = Some(current);
        notices
    }

    /// Number of distinct threads currently tracked as needing you.
    pub fn waiting_count(&self) -> usize {
        self.waiting.as_ref().map_or(0, BTreeSet::len)
    }
}

fn started_ms(a: &Agent) -> f64 {
    model::ms(a.started.as_deref()).unwrap_or(0.0)
}

fn notice_key(agent: &Agent) -> String {
    if let Some((env, id)) = agent
        .remote
        .as_ref()
        .and_then(model::AgentRemote::thread_ref)
    {
        return format!("remote:{env}:{id}");
    }
    if !agent.thread_id.is_empty() {
        agent.thread_id.clone()
    } else {
        agent.id.clone()
    }
}

fn notice_for(agent: &Agent, key: String) -> Notice {
    let cleaned: String = terminal::clean(&agent.title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let thread_title = if cleaned.is_empty() {
        "Untitled".to_owned()
    } else {
        cleaned
    };
    let remote_ref = agent
        .remote
        .as_ref()
        .and_then(model::AgentRemote::thread_ref)
        .map(|(env, id)| (env.to_owned(), id.to_owned()));
    Notice {
        key,
        thread_id: agent.thread_id.clone(),
        remote_ref,
        thread_title,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn agent(id: &str, thread_id: &str, title: &str, status: &str) -> Arc<Agent> {
        Arc::new(Agent {
            kind: "thread".into(),
            id: id.into(),
            thread_id: thread_id.into(),
            title: title.into(),
            status: status.into(),
            ..Agent::default()
        })
    }

    #[test]
    fn suppresses_startup_backlog_and_fires_on_new_waiting_transition() {
        let mut tracker = NeedsYouTracker::new();
        let initial = Snapshot {
            agents: vec![
                agent("a", "a", "Already waiting", "waiting"),
                agent("b", "b", "Still running", "running"),
            ],
            ..Snapshot::default()
        };
        assert!(tracker.update(&initial).is_empty(), "startup backlog is silent");
        assert_eq!(tracker.waiting_count(), 1);

        // Same state: still silent.
        assert!(tracker.update(&initial).is_empty());

        // `b` transitions from running to waiting.
        let next = Snapshot {
            agents: vec![
                agent("a", "a", "Already waiting", "waiting"),
                agent("b", "b", "Still running", "waiting"),
            ],
            ..Snapshot::default()
        };
        let notices = tracker.update(&next);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].thread_id, "b");
        assert_eq!(notices[0].thread_title, "Still running");
        assert_eq!(
            notices[0].link(Some("env-1")).as_deref(),
            Some("t3code://threads/env-1/b")
        );

        // Staying waiting does not re-fire.
        assert!(tracker.update(&next).is_empty());
    }

    #[test]
    fn fires_again_when_a_thread_resumes_and_later_needs_you_again() {
        let mut tracker = NeedsYouTracker::new();
        let waiting = Snapshot {
            agents: vec![agent("t1", "t1", "Build check", "waiting")],
            ..Snapshot::default()
        };
        let running = Snapshot {
            agents: vec![agent("t1", "t1", "Build check", "running")],
            ..Snapshot::default()
        };
        assert!(tracker.update(&waiting).is_empty());
        assert!(tracker.update(&running).is_empty());
        assert_eq!(tracker.waiting_count(), 0);

        let notices = tracker.update(&waiting);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].thread_id, "t1");
    }

    #[test]
    fn deduplicates_parent_and_subagent_sharing_a_thread_and_cleans_titles() {
        let mut tracker = NeedsYouTracker::new();
        assert!(tracker.update(&Snapshot::default()).is_empty());

        let mut child = (*agent("sub-1", "t1", "\tFix\x07  parser\r\n", "waiting")).clone();
        child.kind = "subagent".into();
        let parent = agent("t1", "t1", "\tFix\x07  parser\r\n", "waiting");
        let blank = agent("t2", "t2", "   \x07\t\n  ", "waiting");

        let snap = Snapshot {
            agents: vec![parent, Arc::new(child), blank],
            ..Snapshot::default()
        };
        let notices = tracker.update(&snap);
        assert_eq!(notices.len(), 2);
        assert_eq!(notices[0].thread_id, "t1");
        assert_eq!(notices[0].thread_title, "Fix parser");
        assert_eq!(notices[1].thread_id, "t2");
        assert_eq!(notices[1].thread_title, "Untitled");
    }

    #[test]
    fn detects_waiting_via_pending_request_even_when_status_is_running() {
        let mut tracker = NeedsYouTracker::new();
        assert!(tracker.update(&Snapshot::default()).is_empty());

        let mut a = (*agent("t1", "t1", "Approve deploy", "running")).clone();
        a.requests.push("approval".into());
        let snap = Snapshot {
            agents: vec![Arc::new(a)],
            ..Snapshot::default()
        };
        let notices = tracker.update(&snap);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].thread_title, "Approve deploy");
    }

    #[test]
    fn builds_remote_link_when_agent_is_remote() {
        let mut tracker = NeedsYouTracker::new();
        assert!(tracker.update(&Snapshot::default()).is_empty());

        let mut a = (*agent("r1", "local-shadow", "Remote check", "waiting")).clone();
        a.remote = Some(model::AgentRemote::from_ref("remote-env", "remote-thread"));
        let snap = Snapshot {
            agents: vec![Arc::new(a)],
            ..Snapshot::default()
        };
        let notices = tracker.update(&snap);
        assert_eq!(notices.len(), 1);
        assert_eq!(
            notices[0].link(Some("local-env")).as_deref(),
            Some("t3code://threads/remote-env/remote-thread")
        );
    }
}
