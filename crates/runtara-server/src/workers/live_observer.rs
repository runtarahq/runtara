//! Non-blocking bridge from `runtara-core` instance event persistence, and
//! from a run's managed input requests opening and closing, to the Live SSE
//! event bus.
//!
//! The observer's methods run inline inside every event persistence call and
//! every input registration or read, so they perform zero locks and zero I/O:
//! they parse tiny subtype fields if needed and push a lightweight signal onto
//! an unbounded mpsc channel consumed asynchronously on a background worker
//! task.

use std::sync::{Arc, Weak};

use runtara_core::domain::InstanceStatus;
use runtara_core::instance_handlers::{
    InstanceEventObserver, ObservedInput, PersistedInstanceEvent,
};
use runtara_core::persistence::inputs::InputClosure;
use sqlx::PgPool;
use tokio::sync::mpsc;

use crate::api::services::live_events;
use crate::engine::Engine;
use crate::runtime_client::RuntimeClient;
use crate::shutdown::ShutdownSignal;
use crate::valkey::live_bus::LiveEventBus;
use crate::workers::step_counter::StepCounter;

#[derive(Debug, Clone)]
pub enum LiveInstanceSignal {
    StepChanged {
        instance_id: String,
        step_id: Option<String>,
    },
    /// A request was registered open (`decision.created`).
    InputOpened {
        tenant_id: String,
        instance_id: String,
        request_id: String,
    },
    /// A request closed without a response (`decision.closed`).
    InputClosed {
        tenant_id: String,
        instance_id: String,
        request_id: String,
    },
    TerminalOrSuspended {
        instance_id: String,
        status: InstanceStatus,
    },
    /// A piece of what a step is writing (`ai.output`), for the run's
    /// subscribers as it is written (`run.output`).
    Output {
        instance_id: String,
        output: serde_json::Value,
    },
}

/// The event kind a step streams its output with (`ai-tools`' `chat-turn`
/// with `stream`): `{text, turn}` pieces, then `{done: true, turn}`.
pub const AI_OUTPUT_EVENT: &str = "ai.output";

pub struct LiveInstanceObserver {
    step_counter: Option<Arc<StepCounter>>,
    tx: mpsc::UnboundedSender<LiveInstanceSignal>,
}

impl LiveInstanceObserver {
    pub fn new(
        step_counter: Option<Arc<StepCounter>>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<LiveInstanceSignal>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(Self { step_counter, tx }), rx)
    }
}

impl InstanceEventObserver for LiveInstanceObserver {
    fn on_event_persisted(&self, subtype: Option<&str>) {
        if let Some(counter) = &self.step_counter {
            counter.on_event_persisted(subtype);
        }
    }

    fn on_instance_event(&self, event: &PersistedInstanceEvent<'_>) {
        if let Some("step_debug_start" | "step_debug_end") = event.subtype {
            let step_id = event
                .payload
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
                .and_then(|val| {
                    val.get("step_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                });
            let _ = self.tx.send(LiveInstanceSignal::StepChanged {
                instance_id: event.instance_id.to_string(),
                step_id,
            });
        }

        if event.subtype == Some(AI_OUTPUT_EVENT)
            && let Some(output) = event
                .payload
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        {
            let _ = self.tx.send(LiveInstanceSignal::Output {
                instance_id: event.instance_id.to_string(),
                output,
            });
        }

        if let Some(status) = event.terminal_status {
            let _ = self.tx.send(LiveInstanceSignal::TerminalOrSuspended {
                instance_id: event.instance_id.to_string(),
                status,
            });
        }
    }

    fn on_input_registered(&self, input: &ObservedInput<'_>) {
        let _ = self.tx.send(LiveInstanceSignal::InputOpened {
            tenant_id: input.tenant_id.to_string(),
            instance_id: input.instance_id.to_string(),
            request_id: input.request_id.to_string(),
        });
    }

    fn on_input_closed(&self, input: &ObservedInput<'_>, reason: InputClosure) {
        // A request closed by its run's end is told when the run ends, with
        // the run's other requests.
        if reason == InputClosure::InstanceTerminated {
            return;
        }
        let _ = self.tx.send(LiveInstanceSignal::InputClosed {
            tenant_id: input.tenant_id.to_string(),
            instance_id: input.instance_id.to_string(),
            request_id: input.request_id.to_string(),
        });
    }
}

/// The tenants of runs the consumer has looked up, at most
/// [`RunTenants::MOST`]: forgotten all at once when full, which costs only
/// a lookup each again.
#[derive(Default)]
struct RunTenants(std::collections::HashMap<String, String>);

impl RunTenants {
    const MOST: usize = 4096;

    fn get(&self, instance_id: &str) -> Option<&String> {
        self.0.get(instance_id)
    }

    fn remember(&mut self, instance_id: &str, tenant_id: &str) {
        if self.0.len() >= Self::MOST {
            self.0.clear();
        }
        self.0.insert(instance_id.to_owned(), tenant_id.to_owned());
    }
}

pub fn spawn_live_instance_consumer(
    mut rx: mpsc::UnboundedReceiver<LiveInstanceSignal>,
    pool: PgPool,
    runtime_client: Arc<RuntimeClient>,
    engine: Weak<dyn Engine>,
    bus: Arc<LiveEventBus>,
    shutdown: ShutdownSignal,
) {
    tokio::spawn(async move {
        let mut tenants = RunTenants::default();
        loop {
            let signal = tokio::select! {
                _ = shutdown.clone().wait() => break,
                maybe = rx.recv() => match maybe {
                    Some(sig) => sig,
                    None => break,
                }
            };

            let tenant_id = match &signal {
                // The stored request names its tenant.
                LiveInstanceSignal::InputOpened { tenant_id, .. }
                | LiveInstanceSignal::InputClosed { tenant_id, .. } => tenant_id.clone(),
                // A run streams its output in many pieces: its tenant is
                // looked up once, not for each.
                LiveInstanceSignal::Output { instance_id, .. }
                    if tenants.get(instance_id).is_some() =>
                {
                    tenants.get(instance_id).cloned().unwrap_or_default()
                }
                LiveInstanceSignal::StepChanged { instance_id, .. }
                | LiveInstanceSignal::Output { instance_id, .. }
                | LiveInstanceSignal::TerminalOrSuspended { instance_id, .. } => {
                    match runtara_store_postgres::tenant_scope::system(
                        runtime_client.get_instance_info(instance_id),
                    )
                    .await
                    {
                        Ok(info) => {
                            tenants.remember(instance_id, &info.tenant_id);
                            info.tenant_id
                        }
                        Err(error) => {
                            tracing::warn!(
                                instance_id,
                                %error,
                                "live_observer: failed to resolve instance tenant_id; skipping signal"
                            );
                            continue;
                        }
                    }
                }
            };
            let pool_c = pool.clone();
            let rt_c = runtime_client.clone();
            let engine_arc = engine.upgrade();
            let bus_c = bus.clone();

            runtara_store_postgres::tenant_scope::scoped(tenant_id.clone(), async move {
                match signal {
                    LiveInstanceSignal::StepChanged {
                        instance_id,
                        step_id,
                    } => {
                        live_events::publish_run_step(
                            &pool_c,
                            Some(&rt_c),
                            engine_arc.as_deref(),
                            &bus_c,
                            &tenant_id,
                            &instance_id,
                            step_id.as_deref(),
                        )
                        .await;
                    }
                    LiveInstanceSignal::Output {
                        instance_id,
                        output,
                    } => {
                        bus_c
                            .publish(
                                &tenant_id,
                                crate::valkey::live_bus::LiveBusEventPayload::RunOutput {
                                    run_id: instance_id,
                                    output,
                                },
                            )
                            .await;
                    }
                    LiveInstanceSignal::InputOpened {
                        instance_id,
                        request_id,
                        ..
                    } => {
                        live_events::publish_opened_decision(
                            &pool_c,
                            Some(&rt_c),
                            &bus_c,
                            &tenant_id,
                            &instance_id,
                            &request_id,
                        )
                        .await;
                    }
                    LiveInstanceSignal::InputClosed {
                        instance_id,
                        request_id,
                        ..
                    } => {
                        live_events::publish_closed_decision(
                            &pool_c,
                            Some(&rt_c),
                            &bus_c,
                            &tenant_id,
                            &instance_id,
                            &request_id,
                        )
                        .await;
                    }
                    LiveInstanceSignal::TerminalOrSuspended {
                        instance_id,
                        status,
                    } => {
                        if status.is_terminal()
                            && let Err(error) = rt_c
                                .materialize_instance_ai_usage(&tenant_id, &instance_id)
                                .await
                        {
                            tracing::warn!(
                                tenant_id = %tenant_id,
                                instance_id = %instance_id,
                                %error,
                                "live_observer: failed to materialize instance AI usage"
                            );
                        }
                        live_events::publish_run_lifecycle(
                            &pool_c,
                            Some(&rt_c),
                            engine_arc.as_deref(),
                            &bus_c,
                            &tenant_id,
                            &instance_id,
                            false,
                        )
                        .await;
                        if status.is_terminal() {
                            live_events::publish_terminated_decisions_for_instance(
                                &pool_c,
                                Some(&rt_c),
                                &bus_c,
                                &tenant_id,
                                &instance_id,
                            )
                            .await;
                        }
                    }
                }
            })
            .await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>() -> ObservedInput<'a> {
        ObservedInput {
            tenant_id: "t1",
            instance_id: "inst-1",
            request_id: "req-1",
        }
    }

    #[test]
    fn an_opened_request_is_signalled_with_its_tenant() {
        let (observer, mut rx) = LiveInstanceObserver::new(None);
        observer.on_input_registered(&input());
        match rx.try_recv().unwrap() {
            LiveInstanceSignal::InputOpened {
                tenant_id,
                instance_id,
                request_id,
            } => assert_eq!(
                (
                    tenant_id.as_str(),
                    instance_id.as_str(),
                    request_id.as_str()
                ),
                ("t1", "inst-1", "req-1")
            ),
            other => panic!("unexpected signal {other:?}"),
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_request_closed_by_its_wait_is_signalled_and_one_closed_by_its_run_is_left_to_the_run_end()
    {
        let (observer, mut rx) = LiveInstanceObserver::new(None);
        observer.on_input_closed(&input(), InputClosure::Expired);
        observer.on_input_closed(&input(), InputClosure::Abandoned);
        observer.on_input_closed(&input(), InputClosure::InstanceTerminated);
        for _ in 0..2 {
            assert!(matches!(
                rx.try_recv().unwrap(),
                LiveInstanceSignal::InputClosed { ref tenant_id, ref instance_id, ref request_id }
                    if tenant_id == "t1" && instance_id == "inst-1" && request_id == "req-1"
            ));
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn concurrent_runs_with_same_signal_emit_distinct_instance_scoped_signals() {
        let (observer, mut rx) = LiveInstanceObserver::new(None);
        let req_a = runtara_core::persistence::inputs::request_id("inst-a", "accept_w");
        let req_b = runtara_core::persistence::inputs::request_id("inst-b", "accept_w");
        assert_ne!(req_a, req_b);

        let obs_a = ObservedInput {
            tenant_id: "t1",
            instance_id: "inst-a",
            request_id: &req_a,
        };
        let obs_b = ObservedInput {
            tenant_id: "t1",
            instance_id: "inst-b",
            request_id: &req_b,
        };
        observer.on_input_registered(&obs_a);
        observer.on_input_registered(&obs_b);
        observer.on_input_closed(&obs_a, InputClosure::Abandoned);

        assert!(matches!(
            rx.try_recv().unwrap(),
            LiveInstanceSignal::InputOpened { instance_id, request_id, .. }
                if instance_id == "inst-a" && request_id == req_a
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            LiveInstanceSignal::InputOpened { instance_id, request_id, .. }
                if instance_id == "inst-b" && request_id == req_b
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            LiveInstanceSignal::InputClosed { instance_id, request_id, .. }
                if instance_id == "inst-a" && request_id == req_a
        ));
        assert!(rx.try_recv().is_err());
    }

    /// A step's streamed output reaches the run's subscribers; other custom
    /// events do not.
    #[test]
    fn a_streamed_output_event_is_forwarded_live() {
        let (observer, mut rx) = LiveInstanceObserver::new(None);
        let piece = br#"{"text": "Hel", "turn": 1}"#;
        for subtype in [AI_OUTPUT_EVENT, "something.else"] {
            observer.on_instance_event(&PersistedInstanceEvent {
                instance_id: "run-1",
                event_type: runtara_core::domain::EventType::Custom,
                subtype: Some(subtype),
                payload: Some(piece),
                terminal_status: None,
            });
        }
        match rx.try_recv().unwrap() {
            LiveInstanceSignal::Output {
                instance_id,
                output,
            } => {
                assert_eq!(instance_id, "run-1");
                assert_eq!(output["text"], "Hel");
            }
            other => panic!("not an output: {other:?}"),
        }
        assert!(rx.try_recv().is_err());
    }
}
