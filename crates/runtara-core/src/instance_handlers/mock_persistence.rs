// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Thin fault-injection wrapper around [`InMemoryPersistence`] for
//! `instance_handlers` unit tests.

use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::domain::{InstanceStatus as CoreInstanceStatus, SignalType, WakeReason};
use crate::error::CoreError;
use crate::lifecycle::{Decision, ParkRequest};
use crate::persistence::memory::InMemoryPersistence;
use crate::persistence::{
    CancelledInstance, CheckpointRecord, CompleteInstanceParams, CustomSignalRecord, EventRecord,
    EventVocabulary, InstanceRecord, ListEventsFilter, ListPairedRecordsFilter,
    PairedRecordSummary, Persistence, SignalRecord,
};

/// Fault-injecting persistence wrapper backed by [`InMemoryPersistence`].
#[derive(Default)]
pub struct MockPersistence {
    inner: InMemoryPersistence,
    fail_signal_read: Mutex<bool>,
    fail_register: Mutex<bool>,
    fail_status_update: Mutex<bool>,
    active_instance_count: Mutex<Option<i64>>,
}

impl MockPersistence {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_active_count(self, count: i64) -> Self {
        *self.active_instance_count.lock().unwrap() = Some(count);
        self
    }

    pub fn with_instance(self, instance: InstanceRecord) -> Self {
        self.inner.seed_instance(instance);
        self
    }

    pub fn with_checkpoint(self, checkpoint: CheckpointRecord) -> Self {
        self.inner.seed_checkpoint(checkpoint);
        self
    }

    pub fn with_signal(self, signal: SignalRecord) -> Self {
        self.inner.seed_signal(signal);
        self
    }

    pub fn with_custom_signal(self, signal: CustomSignalRecord) -> Self {
        self.inner.seed_custom_signal(signal);
        self
    }

    pub fn set_fail_signal_read(&self) {
        *self.fail_signal_read.lock().unwrap() = true;
    }

    pub fn set_fail_register(&self) {
        *self.fail_register.lock().unwrap() = true;
    }

    pub fn set_fail_status_update(&self) {
        *self.fail_status_update.lock().unwrap() = true;
    }

    pub fn get_events(&self) -> Vec<EventRecord> {
        self.inner.all_events()
    }
}

pub fn make_instance(
    instance_id: &str,
    tenant_id: &str,
    status: CoreInstanceStatus,
) -> InstanceRecord {
    InstanceRecord {
        run_label: None,
        instance_id: instance_id.to_string(),
        tenant_id: tenant_id.to_string(),
        definition_version: 1,
        status,
        checkpoint_id: None,
        attempt: 1,
        max_attempts: 3,
        created_at: Utc::now(),
        started_at: None,
        finished_at: None,
        input: None,
        output: None,
        error: None,
        sleep_until: None,
        wake_reason: None,
        termination_reason: None,
        exit_code: None,
        recovery_attempts: 0,
        recovery_marker: None,
        parent: None,
        retried_at: None,
        retried_from_step: None,
    }
}

pub fn make_checkpoint(instance_id: &str, checkpoint_id: &str, state: &[u8]) -> CheckpointRecord {
    CheckpointRecord {
        instance_id: instance_id.to_string(),
        checkpoint_id: checkpoint_id.to_string(),
        state: state.to_vec(),
        created_at: Utc::now(),
    }
}

pub fn make_signal(instance_id: &str, signal_type: SignalType) -> SignalRecord {
    SignalRecord {
        command_id: uuid::Uuid::new_v4().to_string(),
        instance_id: instance_id.to_string(),
        signal_type,
        payload: None,
        created_at: Utc::now(),
        acknowledged_at: None,
    }
}

#[async_trait]
impl Persistence for MockPersistence {
    async fn register_instance(&self, instance_id: &str, tenant_id: &str) -> Result<(), CoreError> {
        if *self.fail_register.lock().unwrap() {
            return Err(CoreError::PersistenceError {
                operation: "register_instance".to_string(),
                details: "Mock register failure".to_string(),
            });
        }
        self.inner.register_instance(instance_id, tenant_id).await
    }

    async fn get_instance(&self, instance_id: &str) -> Result<Option<InstanceRecord>, CoreError> {
        self.inner.get_instance(instance_id).await
    }

    async fn update_instance_status(
        &self,
        instance_id: &str,
        status: CoreInstanceStatus,
        started_at: Option<DateTime<Utc>>,
    ) -> Result<(), CoreError> {
        if *self.fail_status_update.lock().unwrap() {
            return Err(CoreError::PersistenceError {
                operation: "update_instance_status".to_string(),
                details: "Mock status update failure".to_string(),
            });
        }
        self.inner
            .update_instance_status(instance_id, status, started_at)
            .await
    }

    async fn update_instance_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<(), CoreError> {
        self.inner
            .update_instance_checkpoint(instance_id, checkpoint_id)
            .await
    }

    async fn complete_instance(
        &self,
        params: CompleteInstanceParams<'_>,
    ) -> Result<bool, CoreError> {
        self.inner.complete_instance(params).await
    }

    async fn save_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        state: &[u8],
    ) -> Result<(), CoreError> {
        self.inner
            .save_checkpoint(instance_id, checkpoint_id, state)
            .await
    }

    async fn load_checkpoint(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CheckpointRecord>, CoreError> {
        self.inner.load_checkpoint(instance_id, checkpoint_id).await
    }

    async fn list_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        limit: i64,
        offset: i64,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<Vec<CheckpointRecord>, CoreError> {
        self.inner
            .list_checkpoints(
                instance_id,
                checkpoint_id,
                limit,
                offset,
                created_after,
                created_before,
            )
            .await
    }

    async fn count_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<i64, CoreError> {
        self.inner
            .count_checkpoints(instance_id, checkpoint_id, created_after, created_before)
            .await
    }

    async fn list_visible_checkpoints(
        &self,
        instance_id: &str,
        checkpoint_id: Option<&str>,
        limit: i64,
        offset: i64,
        created_after: Option<DateTime<Utc>>,
        created_before: Option<DateTime<Utc>>,
    ) -> Result<(Vec<CheckpointRecord>, i64), CoreError> {
        self.inner
            .list_visible_checkpoints(
                instance_id,
                checkpoint_id,
                limit,
                offset,
                created_after,
                created_before,
            )
            .await
    }

    async fn insert_event(&self, event: &EventRecord) -> Result<(), CoreError> {
        self.inner.insert_event(event).await
    }

    async fn insert_signal(
        &self,
        instance_id: &str,
        signal_type: SignalType,
        payload: &[u8],
    ) -> Result<(), CoreError> {
        self.inner
            .insert_signal(instance_id, signal_type, payload)
            .await
    }

    async fn get_pending_signal(
        &self,
        instance_id: &str,
    ) -> Result<Option<SignalRecord>, CoreError> {
        if *self.fail_signal_read.lock().unwrap() {
            return Err(CoreError::PersistenceError {
                operation: "get_pending_signal".to_string(),
                details: "Mock signal read failure".to_string(),
            });
        }
        self.inner.get_pending_signal(instance_id).await
    }

    async fn apply_lifecycle_command(
        &self,
        instance_id: &str,
        command_id: &str,
        signal_type: SignalType,
    ) -> Result<Decision, CoreError> {
        self.inner
            .apply_lifecycle_command(instance_id, command_id, signal_type)
            .await
    }

    async fn park_instance(
        &self,
        instance_id: &str,
        request: ParkRequest,
    ) -> Result<Decision, CoreError> {
        self.inner.park_instance(instance_id, request).await
    }

    async fn cancel_suspended_instances(
        &self,
        instance_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<CancelledInstance>, CoreError> {
        self.inner
            .cancel_suspended_instances(instance_id, limit)
            .await
    }

    async fn put_custom_signal(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        payload: &[u8],
    ) -> Result<String, CoreError> {
        self.inner
            .put_custom_signal(instance_id, checkpoint_id, payload)
            .await
    }

    async fn get_custom_signal(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
    ) -> Result<Option<CustomSignalRecord>, CoreError> {
        self.inner
            .get_custom_signal(instance_id, checkpoint_id)
            .await
    }

    async fn save_retry_attempt(
        &self,
        instance_id: &str,
        checkpoint_id: &str,
        attempt: i32,
        error_message: Option<&str>,
    ) -> Result<(), CoreError> {
        self.inner
            .save_retry_attempt(instance_id, checkpoint_id, attempt, error_message)
            .await
    }

    async fn list_instances(
        &self,
        tenant_id: Option<&str>,
        status: Option<CoreInstanceStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        self.inner
            .list_instances(tenant_id, status, limit, offset)
            .await
    }

    async fn health_check(&self) -> Result<bool, CoreError> {
        self.inner.health_check().await
    }

    async fn count_active_instances(&self) -> Result<i64, CoreError> {
        if let Some(count) = *self.active_instance_count.lock().unwrap() {
            return Ok(count);
        }
        self.inner.count_active_instances().await
    }

    async fn schedule_wake(
        &self,
        instance_id: &str,
        sleep_until: DateTime<Utc>,
        reason: WakeReason,
    ) -> Result<(), CoreError> {
        self.inner
            .schedule_wake(instance_id, sleep_until, reason)
            .await
    }

    async fn clear_instance_sleep(&self, instance_id: &str) -> Result<(), CoreError> {
        self.inner.clear_instance_sleep(instance_id).await
    }

    async fn claim_sleeping_instance(&self, instance_id: &str) -> Result<bool, CoreError> {
        self.inner.claim_sleeping_instance(instance_id).await
    }

    async fn get_sleeping_instances_due(
        &self,
        limit: i64,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        self.inner.get_sleeping_instances_due(limit).await
    }

    async fn claim_sleeping_instances_due(
        &self,
        limit: i64,
        retry_at: DateTime<Utc>,
    ) -> Result<Vec<InstanceRecord>, CoreError> {
        self.inner
            .claim_sleeping_instances_due(limit, retry_at)
            .await
    }

    async fn list_events(
        &self,
        instance_id: &str,
        filter: &ListEventsFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<EventRecord>, CoreError> {
        self.inner
            .list_events(instance_id, filter, limit, offset)
            .await
    }

    async fn count_events(
        &self,
        instance_id: &str,
        filter: &ListEventsFilter,
    ) -> Result<i64, CoreError> {
        self.inner.count_events(instance_id, filter).await
    }

    async fn list_paired_records(
        &self,
        instance_id: &str,
        vocabulary: &EventVocabulary,
        filter: &ListPairedRecordsFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<PairedRecordSummary>, CoreError> {
        self.inner
            .list_paired_records(instance_id, vocabulary, filter, limit, offset)
            .await
    }

    async fn count_paired_records(
        &self,
        instance_id: &str,
        vocabulary: &EventVocabulary,
        filter: &ListPairedRecordsFilter,
    ) -> Result<i64, CoreError> {
        self.inner
            .count_paired_records(instance_id, vocabulary, filter)
            .await
    }
}
