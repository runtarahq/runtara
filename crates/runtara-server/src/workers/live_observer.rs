//! Non-blocking bridge from `runtara-core` instance event persistence to the
//! Live SSE event bus.
//!
//! `on_event_persisted` and `on_instance_event` run inline inside every event
//! persistence call, so they perform zero locks and zero I/O: they parse tiny
//! subtype fields if needed and push a lightweight signal onto an unbounded
//! mpsc channel consumed asynchronously on a background worker task.

use std::sync::{Arc, Weak};

use runtara_core::domain::InstanceStatus;
use runtara_core::instance_handlers::{InstanceEventObserver, PersistedInstanceEvent};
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
    ExternalInputRequested {
        instance_id: String,
    },
    TerminalOrSuspended {
        instance_id: String,
        status: InstanceStatus,
    },
}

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
        if let Some(subtype) = event.subtype {
            match subtype {
                "step_debug_start" | "step_debug_end" => {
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
                "external_input_requested" => {
                    let _ = self.tx.send(LiveInstanceSignal::ExternalInputRequested {
                        instance_id: event.instance_id.to_string(),
                    });
                }
                _ => {}
            }
        }

        if let Some(status) = event.terminal_status {
            let _ = self.tx.send(LiveInstanceSignal::TerminalOrSuspended {
                instance_id: event.instance_id.to_string(),
                status,
            });
        }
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
        loop {
            let signal = tokio::select! {
                _ = shutdown.clone().wait() => break,
                maybe = rx.recv() => match maybe {
                    Some(sig) => sig,
                    None => break,
                }
            };

            let instance_id = match &signal {
                LiveInstanceSignal::StepChanged { instance_id, .. }
                | LiveInstanceSignal::ExternalInputRequested { instance_id }
                | LiveInstanceSignal::TerminalOrSuspended { instance_id, .. } => {
                    instance_id.as_str()
                }
            };

            let info = match runtara_store_postgres::tenant_scope::system(
                runtime_client.get_instance_info(instance_id),
            )
            .await
            {
                Ok(info) => info,
                Err(error) => {
                    tracing::warn!(
                        instance_id,
                        %error,
                        "live_observer: failed to resolve instance tenant_id; skipping signal"
                    );
                    continue;
                }
            };
            let tenant_id = info.tenant_id.clone();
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
                    LiveInstanceSignal::ExternalInputRequested { instance_id } => {
                        live_events::publish_open_decisions_for_instance(
                            &pool_c,
                            Some(&rt_c),
                            &bus_c,
                            &tenant_id,
                            &instance_id,
                        )
                        .await;
                    }
                    LiveInstanceSignal::TerminalOrSuspended {
                        instance_id,
                        status,
                    } => {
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
                        if matches!(status, InstanceStatus::Failed | InstanceStatus::Cancelled) {
                            live_events::publish_waiting_count(
                                &pool_c,
                                Some(&rt_c),
                                &bus_c,
                                &tenant_id,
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
