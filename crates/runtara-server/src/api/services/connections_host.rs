//! Host hooks implementation bridging `runtara-connections` to `SpaceService` + `Engine`.

use std::sync::{Arc, OnceLock};

use runtara_connections::{
    ConnectionChangeKind, ConnectionHostError, ConnectionHostHooks, ConnectionSummaryQuery,
    HostHookFuture,
};
use sqlx::PgPool;

use crate::api::dto::common::ApiResponse;
use crate::api::repositories::spaces::SpaceRepository;
use crate::api::services::live_events;
use crate::api::services::spaces::{SpaceError, SpaceService};
use crate::engine::Engine;
use crate::valkey::live_bus::LiveEventBus;

pub struct ServerConnectionHostHooks {
    pool: PgPool,
    spaces: SpaceService,
    engine: OnceLock<Arc<dyn Engine>>,
    live_bus: OnceLock<Arc<LiveEventBus>>,
}

impl ServerConnectionHostHooks {
    pub fn new(pool: PgPool) -> Self {
        Self {
            spaces: SpaceService::new(SpaceRepository::new(pool.clone())),
            pool,
            engine: OnceLock::new(),
            live_bus: OnceLock::new(),
        }
    }

    pub fn set_engine(&self, engine: Arc<dyn Engine>) {
        let _ = self.engine.set(engine);
    }

    pub fn set_live_bus(&self, bus: Arc<LiveEventBus>) {
        let _ = self.live_bus.set(bus);
    }

    fn engine(&self) -> Result<Arc<dyn Engine>, ConnectionHostError> {
        self.engine
            .get()
            .cloned()
            .ok_or_else(|| ConnectionHostError::Internal("engine not initialized".to_string()))
    }
}

fn map_space_error(err: SpaceError) -> ConnectionHostError {
    match err {
        SpaceError::NotFound(msg) => ConnectionHostError::NotFound(msg),
        SpaceError::InvalidRequest(msg) | SpaceError::Validation { message: msg, .. } => {
            ConnectionHostError::Invalid(msg)
        }
        other => ConnectionHostError::Internal(format!("{other:?}")),
    }
}

impl ConnectionHostHooks for ServerConnectionHostHooks {
    fn run_connection_hook<'a>(
        &'a self,
        request: runtara_connections::hooks::HookRequest,
        http: std::sync::Arc<dyn runtara_connections::hooks::HookHttp>,
    ) -> HostHookFuture<'a, Vec<u8>> {
        Box::pin(async move {
            crate::connection_hooks_placed::run(request, http)
                .await
                .map_err(ConnectionHostError::Internal)
        })
    }

    fn resolve_space_and_tags<'a>(
        &'a self,
        tenant_id: &'a str,
        space_id: Option<&'a str>,
        tags: Option<&'a [String]>,
        default_to_top: bool,
    ) -> HostHookFuture<'a, (Option<String>, Vec<String>)> {
        Box::pin(async move {
            self.spaces
                .validate_space_and_tags(tenant_id, space_id, tags, default_to_top)
                .await
                .map_err(map_space_error)
        })
    }

    fn connection_used_by<'a>(
        &'a self,
        tenant_id: &'a str,
        connection_id: &'a str,
    ) -> HostHookFuture<'a, Vec<serde_json::Value>> {
        Box::pin(async move {
            let engine = self.engine()?;
            let list = self
                .spaces
                .connection_used_by(tenant_id, engine.as_ref(), connection_id)
                .await
                .map_err(map_space_error)?;
            list.into_iter()
                .map(|w| {
                    serde_json::to_value(w)
                        .map_err(|e| ConnectionHostError::Internal(e.to_string()))
                })
                .collect()
        })
    }

    fn list_connection_summaries<'a>(
        &'a self,
        tenant_id: &'a str,
        query: ConnectionSummaryQuery,
    ) -> HostHookFuture<'a, Option<serde_json::Value>> {
        Box::pin(async move {
            let engine = self.engine()?;
            let page = self
                .spaces
                .list_connection_summaries(
                    tenant_id,
                    engine.as_ref(),
                    query.space_id.as_deref(),
                    query.cut.as_deref(),
                    query.deep,
                    query.q.as_deref(),
                    query.flag.as_deref(),
                    query.sort.as_deref(),
                    query.page,
                    query.size,
                )
                .await
                .map_err(map_space_error)?;
            let value = serde_json::to_value(ApiResponse::success(page))
                .map_err(|e| ConnectionHostError::Internal(e.to_string()))?;
            Ok(Some(value))
        })
    }

    fn connection_overview<'a>(
        &'a self,
        tenant_id: &'a str,
        connection_id: &'a str,
    ) -> HostHookFuture<'a, Option<serde_json::Value>> {
        Box::pin(async move {
            let engine = self.engine()?;
            let Some(overview) = self
                .spaces
                .connection_overview(tenant_id, engine.as_ref(), connection_id)
                .await
                .map_err(map_space_error)?
            else {
                return Ok(None);
            };
            let value = serde_json::to_value(ApiResponse::success(overview))
                .map_err(|e| ConnectionHostError::Internal(e.to_string()))?;
            Ok(Some(value))
        })
    }

    fn on_connection_changed<'a>(
        &'a self,
        tenant_id: &'a str,
        connection_id: &'a str,
        kind: ConnectionChangeKind,
    ) -> HostHookFuture<'a, ()> {
        Box::pin(async move {
            let (Some(engine), Some(bus)) = (self.engine.get(), self.live_bus.get()) else {
                return Ok(());
            };
            match kind {
                ConnectionChangeKind::Upserted {
                    prev_space_id,
                    prev_tags,
                } => {
                    live_events::publish_connection_changed(
                        &self.pool,
                        engine.as_ref(),
                        bus.as_ref(),
                        tenant_id,
                        connection_id,
                        prev_space_id.as_deref(),
                        &prev_tags,
                    )
                    .await;
                }
                ConnectionChangeKind::Deleted { space_id, tags } => {
                    live_events::publish_connection_deleted(
                        &self.pool,
                        engine.as_ref(),
                        bus.as_ref(),
                        tenant_id,
                        space_id.as_deref(),
                        &tags,
                    )
                    .await;
                }
            }
            Ok(())
        })
    }
}
