//! Runs the daemon-owned prompt queue.
//!
//! The queue was already in the right place: the daemon owns it, SQLite persists it across
//! restarts, and `agent.queue_updated` broadcasts every change so each client sees the same list.
//! A client's own outbox sits in front of that purely as an offline buffer.
//!
//! What was missing is that nothing *ran* it. Every drain site lived inside a reactive path —
//! the tail of a turn, a tmux reconcile, an infra-health recovery — so a prompt only moved when
//! something else happened to look. Queue an item from your phone against an agent that is sitting
//! idle with no tmux pane being polled and nothing ever picks it up. The UI said "Paused — click
//! Send now to run", which was accurate and the wrong behaviour: a work queue that needs a human
//! to press play for every item is a list, not a queue.
//!
//! So this is the missing half — one supervisor that drains any runnable item the moment its agent
//! is settled and idle.

use std::collections::HashSet;
use std::time::Duration;

use metrodeck_protocol::EntityStatus;

use crate::state::AppState;

/// How often to look for drainable queues.
///
/// Fast enough that a queued prompt feels automatic, slow enough to stay invisible: a pass is a
/// store read plus an in-memory queue peek per session, with no tmux or network I/O.
pub(crate) const QUEUE_SUPERVISOR_TICK_SECS: u64 = 5;

/// Consecutive idle observations required before draining.
///
/// `Idle` flaps at the end of a turn — the pane goes quiet a beat before the transcript settles,
/// and the reconcile path can publish `Idle` and then take it back. Dispatching into that window
/// puts a prompt into a session that is still finishing, which is how prompts end up pasted into a
/// mid-execution TUI and lost. Two passes costs a few seconds of latency and removes the flap.
pub(crate) const QUEUE_DRAIN_IDLE_PASSES: u32 = 2;

/// Everything the drain decision looks at, so the decision itself can be tested without a daemon.
#[derive(Debug, Clone)]
pub(crate) struct QueueDrainInput {
    pub status: EntityStatus,
    /// Consecutive passes this agent has been observed idle, reset by anything else.
    pub idle_passes: u32,
    /// A turn watcher holds this agent.
    pub watcher_active: bool,
    /// This daemon is configured to run agents itself.
    pub local_exec_enabled: bool,
    /// At least one queued item is not parked waiting on infrastructure.
    pub has_runnable_item: bool,
    /// True when the agent's live terminal or ACP session is physically blocked on a modal
    /// permission/trust prompt. False when `NeedsInput` is only from an async MetroDeck
    /// `ask_user` / Inbox question card while the CLI prompt is free.
    pub blocking_input_dialog: bool,
}

/// Whether to start the next queued prompt for this agent now.
pub(crate) fn should_drain_queue_now(input: &QueueDrainInput) -> bool {
    if !input.local_exec_enabled {
        // Someone else runs the agents; draining here would spawn a competing child.
        return false;
    }
    if !input.has_runnable_item {
        return false;
    }
    if input.watcher_active {
        // A turn is in flight. Its own tail-drain takes the next item, which keeps a single
        // conversation in order rather than racing a second one into it.
        return false;
    }
    // `Idle`, `WaitingOnSubagents`, and non-blocking `NeedsInput` (async `ask_user` question cards).
    //
    // In `WaitingOnSubagents`, the parent turn has already finished and only background subagents
    // or shells remain running — the CLI is sitting at its input prompt (tmux) or between turns
    // (ACP), so queued prompts and inter-agent messages can be driven immediately without waiting
    // for every background task to finish (and without cancelling them).
    //
    // In `NeedsInput`, only a *live blocking modal dialog* (`blocking_input_dialog == true`, such
    // as a tool-permission or trust prompt expecting `y`) pauses the queue. Async MetroDeck
    // `ask_user` questions stay docked in the UI without pausing queued messages.
    if input.status == EntityStatus::NeedsInput {
        if input.blocking_input_dialog {
            return false;
        }
    } else if !matches!(
        input.status,
        EntityStatus::Idle | EntityStatus::WaitingOnSubagents
    ) {
        return false;
    }
    input.idle_passes >= QUEUE_DRAIN_IDLE_PASSES
}

/// One sweep: drain the head item of every queue whose agent is settled and idle.
pub async fn run_queue_drain_pass(state: &AppState) {
    let local_exec_enabled = state.config.enable_local_agent_exec;
    if !local_exec_enabled {
        state
            .queue_idle_streaks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        return;
    }
    // Fast path: when no agent has any runnable queued prompt in RAM, skip the periodic
    // SQLite `list_agent_sessions()` scan completely.
    if !crate::engine::has_any_runnable_queued_prompts() {
        let mut counts = state
            .queue_idle_streaks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !counts.is_empty() {
            counts.clear();
        }
        return;
    }
    let Ok(sessions) = state.store.list_agent_sessions() else {
        return;
    };

    // First pass (no I/O): identify sessions with runnable queued items and no active watcher
    // that need live reconciliation (`Working`) or parent-turn readiness confirmation
    // (`WaitingOnSubagents`). Sessions with empty queues incur zero tmux/ACP I/O.
    let mut effective_statuses: std::collections::HashMap<String, EntityStatus> =
        std::collections::HashMap::with_capacity(sessions.len());
    let mut waiting_parent_ready: HashSet<String> = HashSet::new();
    let mut needs_input_ready: HashSet<String> = HashSet::new();

    for spec in &sessions {
        let watcher_active = crate::engine::is_agent_turn_active(&spec.entity_id);
        let has_runnable_item = crate::engine::list_queued_prompts(&spec.entity_id)
            .iter()
            .any(|item| item.is_runnable());

        let mut eff = spec.status;
        if has_runnable_item && !watcher_active {
            if eff == EntityStatus::Working {
                // Self-heal stale/orphaned `Working` sessions that have piled-up queued messages
                // even when no UI client is actively polling `/reconcile` for that session.
                eff = crate::engine::reconcile_working_status_from_tmux(state, spec).await;
            }
            if eff == EntityStatus::WaitingOnSubagents {
                let (ready, _) =
                    crate::engine::is_waiting_on_subagents_parent_turn_ready(state, spec).await;
                if ready {
                    waiting_parent_ready.insert(spec.entity_id.clone());
                }
            } else if eff == EntityStatus::NeedsInput
                && crate::engine::is_needs_input_agent_ready_for_queue_drain(state, spec).await
            {
                needs_input_ready.insert(spec.entity_id.clone());
            }
        }
        effective_statuses.insert(spec.entity_id.clone(), eff);
    }

    let mut counts = state
        .queue_idle_streaks
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut live: HashSet<String> = HashSet::with_capacity(sessions.len());

    for spec in sessions {
        live.insert(spec.entity_id.clone());

        let watcher_active = crate::engine::is_agent_turn_active(&spec.entity_id);
        let eff_status = effective_statuses
            .get(&spec.entity_id)
            .copied()
            .unwrap_or(spec.status);
        let blocking_input_dialog =
            eff_status == EntityStatus::NeedsInput && !needs_input_ready.contains(&spec.entity_id);
        let ready_to_count = !watcher_active
            && (matches!(eff_status, EntityStatus::Idle)
                || (matches!(eff_status, EntityStatus::WaitingOnSubagents)
                    && waiting_parent_ready.contains(&spec.entity_id))
                || (matches!(eff_status, EntityStatus::NeedsInput) && !blocking_input_dialog));

        let idle_passes = if ready_to_count {
            let entry = counts.entry(spec.entity_id.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
            *entry
        } else {
            counts.remove(&spec.entity_id);
            0
        };

        // Cheapest discriminator last: most sessions have an empty queue, and this reads it.
        let has_runnable_item = crate::engine::list_queued_prompts(&spec.entity_id)
            .iter()
            .any(|item| item.is_runnable());

        let input = QueueDrainInput {
            status: eff_status,
            idle_passes,
            watcher_active,
            local_exec_enabled,
            has_runnable_item,
            blocking_input_dialog,
        };
        if !should_drain_queue_now(&input) {
            continue;
        }

        if crate::engine::dispatch_next_queued_prompt(state, &spec) {
            tracing::info!(
                agent_id = %spec.entity_id,
                status = ?eff_status,
                "queue supervisor dispatched a queued prompt to a ready agent"
            );
            // It is `Working` now. Make it earn the idle streak again before the next item, so a
            // deep queue drains one turn at a time instead of all at once on the following pass.
            counts.remove(&spec.entity_id);
        }
    }

    // Sessions that no longer exist must not keep a streak around for a recycled id to inherit.
    counts.retain(|agent_id, _| live.contains(agent_id));
}

/// Start the queue supervisor for the lifetime of the daemon.
pub fn spawn_prompt_queue_supervisor(state: AppState) {
    tokio::spawn(async move {
        // Nothing to catch up on instantly: anything queued across a restart has waited already,
        // and a boot-time burst would collide with the recovery supervisor still reattaching
        // sessions. Let the agents settle, then fall into the normal cadence.
        tokio::time::sleep(Duration::from_secs(QUEUE_SUPERVISOR_TICK_SECS)).await;

        let mut interval = tokio::time::interval(Duration::from_secs(QUEUE_SUPERVISOR_TICK_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            run_queue_drain_pass(&state).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent that has been idle long enough, with something runnable waiting.
    fn drainable() -> QueueDrainInput {
        QueueDrainInput {
            status: EntityStatus::Idle,
            idle_passes: QUEUE_DRAIN_IDLE_PASSES,
            watcher_active: false,
            local_exec_enabled: true,
            has_runnable_item: true,
            blocking_input_dialog: false,
        }
    }

    #[test]
    fn a_settled_idle_agent_with_a_runnable_item_drains() {
        // The whole point: this case used to require a human pressing "Send now".
        assert!(should_drain_queue_now(&drainable()));
    }

    #[test]
    fn an_empty_queue_is_not_drained() {
        let input = QueueDrainInput {
            has_runnable_item: false,
            ..drainable()
        };
        assert!(!should_drain_queue_now(&input));
    }

    #[test]
    fn a_queue_of_only_infra_parked_items_is_not_drained() {
        // `has_runnable_item` is false when every item is `waiting_for_infra`. Those are waiting on
        // a host to come back, and starting one now would fail the same way it already did.
        let input = QueueDrainInput {
            has_runnable_item: false,
            ..drainable()
        };
        assert!(!should_drain_queue_now(&input));
    }

    #[test]
    fn an_agent_with_a_live_turn_is_never_drained_into() {
        // Two turns on one transcript is the failure the claim exists to prevent; the decision
        // should not even get that far.
        let input = QueueDrainInput {
            watcher_active: true,
            ..drainable()
        };
        assert!(!should_drain_queue_now(&input));
    }

    #[test]
    fn a_daemon_that_does_not_run_agents_never_drains() {
        // Draining here would spawn a child competing with whatever actually owns the agent.
        let input = QueueDrainInput {
            local_exec_enabled: false,
            ..drainable()
        };
        assert!(!should_drain_queue_now(&input));
    }

    #[test]
    fn idle_must_settle_before_anything_is_dispatched() {
        for passes in 0..QUEUE_DRAIN_IDLE_PASSES {
            let input = QueueDrainInput {
                idle_passes: passes,
                ..drainable()
            };
            assert!(
                !should_drain_queue_now(&input),
                "drained after only {passes} idle pass(es)"
            );
        }
        // And the threshold itself is enough.
        assert!(should_drain_queue_now(&QueueDrainInput {
            idle_passes: QUEUE_DRAIN_IDLE_PASSES,
            ..drainable()
        }));
    }

    #[test]
    fn the_settle_window_is_more_than_one_observation() {
        // A single sample cannot tell a finished turn from the flap at the end of one, so the
        // threshold has to be above 1 for the check to mean anything.
        assert!(
            QUEUE_DRAIN_IDLE_PASSES >= 2,
            "a {QUEUE_DRAIN_IDLE_PASSES}-pass threshold does not filter end-of-turn flap"
        );
    }

    #[test]
    fn needs_input_with_blocking_dialog_is_not_treated_as_drainable() {
        // The hazard case: the agent is holding a live modal trust or tool-permission prompt,
        // and the next queued item is prose. Sending it answers the dialog with nonsense.
        let input = QueueDrainInput {
            status: EntityStatus::NeedsInput,
            blocking_input_dialog: true,
            ..drainable()
        };
        assert!(!should_drain_queue_now(&input));
    }

    #[test]
    fn needs_input_from_async_question_without_blocking_dialog_drains_automatically() {
        // Async MetroDeck `ask_user` / Inbox question cards stay docked in the UI while the
        // agent's CLI prompt is completely free — queued messages must NOT pause waiting for them.
        let input = QueueDrainInput {
            status: EntityStatus::NeedsInput,
            blocking_input_dialog: false,
            ..drainable()
        };
        assert!(should_drain_queue_now(&input));
    }

    #[test]
    fn only_idle_waiting_on_subagents_and_nonblocking_needs_input_drain() {
        // Stated exhaustively, so adding a status to the protocol cannot quietly opt into draining.
        let statuses = [
            EntityStatus::Unknown,
            EntityStatus::Provisioning,
            EntityStatus::Active,
            EntityStatus::Idle,
            EntityStatus::Working,
            EntityStatus::WaitingOnSubagents,
            EntityStatus::NeedsInput,
            EntityStatus::Degraded,
            EntityStatus::Stopped,
            EntityStatus::Error,
        ];
        for status in statuses {
            let expected = matches!(
                status,
                EntityStatus::Idle | EntityStatus::WaitingOnSubagents
            );
            let input = QueueDrainInput {
                status,
                blocking_input_dialog: status == EntityStatus::NeedsInput,
                ..drainable()
            };
            assert_eq!(
                should_drain_queue_now(&input),
                expected,
                "unexpected drain decision for {status:?}"
            );
        }
    }

    #[test]
    fn the_tick_is_frequent_enough_to_feel_automatic() {
        // Worst case before a queued prompt starts is roughly tick * passes; past about half a
        // minute it stops reading as automatic and the complaint this fixes comes back.
        let worst_case_secs = QUEUE_SUPERVISOR_TICK_SECS * u64::from(QUEUE_DRAIN_IDLE_PASSES);
        assert!(
            worst_case_secs <= 30,
            "{worst_case_secs}s to start a queued prompt is too slow to feel automatic"
        );
    }
}
