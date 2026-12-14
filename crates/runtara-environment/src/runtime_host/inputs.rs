//! Managed-input operations bound to trusted root or child execution authority.
use super::*;
use runtara_component_host::runtime_host::{AcceptedInput, InputActor, RuntimeInputState};
use runtara_core::instance_handlers::ObservedInput;
use runtara_core::persistence::inputs::{
    InputAuthority, InputClosure, InputRequest, InputRequestSpec, InputRequests, InputState,
    request_id,
};

fn extract_input_actor(
    answered_by: Option<&str>,
    acceptance_context: Option<&[u8]>,
) -> Option<InputActor> {
    if let Some(bytes) = acceptance_context
        && let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(bytes)
        && parsed.get("source").and_then(serde_json::Value::as_str) == Some("user")
    {
        let scope = parsed.get("scope");
        let id = scope
            .and_then(|s| s.get("userId"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| answered_by.filter(|s| !s.is_empty()).map(str::to_owned));
        if let Some(id) = id {
            let name = scope
                .and_then(|s| s.get("name"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let email = scope
                .and_then(|s| s.get("email"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            return Some(InputActor { id, name, email });
        }
    }
    answered_by.filter(|s| !s.is_empty()).map(|id| InputActor {
        id: id.to_owned(),
        name: None,
        email: None,
    })
}

pub(super) fn state(value: InputState) -> RuntimeInputState {
    match value {
        InputState::Open => RuntimeInputState::Open,
        InputState::Accepted { receipt } => RuntimeInputState::Accepted(AcceptedInput {
            payload: receipt.payload,
            note: receipt.note,
            answered_by: extract_input_actor(
                receipt.answered_by.as_deref(),
                receipt.acceptance_context.as_deref(),
            ),
            accepted_at: Some(receipt.accepted_at.to_rfc3339()),
        }),
        InputState::Closed { reason, .. } => RuntimeInputState::Closed(reason.as_str().into()),
    }
}

fn observed(request: &InputRequest) -> ObservedInput<'_> {
    ObservedInput {
        tenant_id: &request.tenant_id,
        instance_id: &request.instance_id,
        request_id: &request.request_id,
    }
}

impl PersistenceRuntimeHost {
    /// Tell the observer, if any, what the stored record of a request says:
    /// open once registered, or closed without a response. An accepted
    /// request is told by whoever accepted it.
    fn observe_input(&self, request: &InputRequest, registered: bool) {
        let Some(observer) = &self.state.event_observer else {
            return;
        };
        match &request.state {
            InputState::Open if registered => observer.on_input_registered(&observed(request)),
            InputState::Closed { reason, .. } => {
                observer.on_input_closed(&observed(request), *reason)
            }
            _ => {}
        }
    }

    pub(super) fn inputs(&self) -> Result<&dyn InputRequests, String> {
        self.state
            .persistence
            .input_requests()
            .ok_or_else(|| "persistence does not support managed inputs".into())
    }

    /// Rebase a guest deadline (minted from this host's `now-ms`) onto the
    /// persistence clock that decides expiry.
    pub(super) async fn persistence_deadline(
        &self,
        deadline: Option<u64>,
    ) -> Result<Option<u64>, String> {
        let host_now = runtara_component_host::runtime_host::RuntimeHost::now_ms(self)?;
        runtara_core::persistence::inputs::persistence_deadline_ms(
            self.inputs()?,
            deadline,
            host_now,
        )
        .await
        .map_err(Self::err)
    }

    async fn input_authority(&self) -> Result<InputAuthority, String> {
        if let Some(lease) = self.root_lease.get() {
            return Ok(InputAuthority::LeasedRoot(lease.clone()));
        }
        let root = self
            .state
            .persistence
            .get_instance_meta(&self.instance_id)
            .await
            .map_err(Self::err)?
            .ok_or_else(|| "input instance not found".to_owned())?;
        Ok(InputAuthority::Root {
            tenant_id: root.tenant_id,
            instance_id: self.instance_id.clone(),
        })
    }

    pub(super) async fn register_managed_input(
        &self,
        descriptor: Vec<u8>,
        deadline: Option<u64>,
    ) -> Result<(), String> {
        let deadline = self.persistence_deadline(deadline).await?;
        let spec = InputRequestSpec::from_descriptor(&descriptor, deadline).map_err(Self::err)?;
        let owner = self.input_authority().await?;
        let request = self
            .inputs()?
            .register_input(&owner, &spec)
            .await
            .map_err(Self::err)?;
        self.observe_input(&request, true);
        Ok(())
    }

    pub(super) async fn poll_managed_input(
        &self,
        signal: String,
    ) -> Result<RuntimeInputState, String> {
        let owner = self.input_authority().await?;
        let request = self
            .inputs()?
            .poll_input(&owner, &request_id(&self.instance_id, &signal))
            .await
            .map_err(Self::err)?;
        if request.spec.signal_id != signal {
            return Err("input signal identity mismatch".into());
        }
        self.observe_input(&request, false);
        Ok(state(request.state))
    }

    pub(super) async fn close_managed_input(
        &self,
        signal: String,
    ) -> Result<RuntimeInputState, String> {
        let owner = self.input_authority().await?;
        let request = self
            .inputs()?
            .close_input(
                &owner,
                &request_id(&self.instance_id, &signal),
                InputClosure::Abandoned,
            )
            .await
            .map_err(Self::err)?;
        if request.spec.signal_id != signal {
            return Err("input signal identity mismatch".into());
        }
        self.observe_input(&request, false);
        Ok(state(request.state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_core::domain::InstanceStatus;
    use runtara_core::persistence::inputs::submit_input;
    use runtara_core::persistence::memory::InMemoryPersistence;
    use serde_json::json;

    async fn fixture() -> (Arc<InMemoryPersistence>, PersistenceRuntimeHost) {
        let p = Arc::new(InMemoryPersistence::new());
        p.register_instance("input-root", "input-tenant")
            .await
            .unwrap();
        p.update_instance_status("input-root", InstanceStatus::Running, None)
            .await
            .unwrap();
        let host = PersistenceRuntimeHost::from_persistence(p.clone(), "input-root".into(), false);
        (p, host)
    }

    fn descriptor() -> Vec<u8> {
        serde_json::to_vec(&json!({
            "signal_id": "wait-one",
            "step_id": "ask",
            "response_schema": { "answer": { "type": "string", "required": true } }
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn managed_input_survives_without_debug_events() {
        let (p, host) = fixture().await;
        host.register_input(descriptor(), None).await.unwrap();
        assert_eq!(
            host.poll_input("wait-one".into()).await.unwrap(),
            RuntimeInputState::Open
        );
        assert!(
            submit_input(
                p.input_requests().unwrap(),
                "input-tenant",
                "input-root",
                &request_id("input-root", "wait-one"),
                "reply",
                &json!({"answer":false})
            )
            .await
            .is_err()
        );
        let receipt = submit_input(
            p.input_requests().unwrap(),
            "input-tenant",
            "input-root",
            &request_id("input-root", "wait-one"),
            "reply",
            &json!({"answer":"yes"}),
        )
        .await
        .unwrap();
        host.register_input(descriptor(), None).await.unwrap();
        assert_eq!(
            host.poll_input("wait-one".into()).await.unwrap(),
            RuntimeInputState::Accepted(AcceptedInput {
                payload: receipt.payload.clone(),
                note: None,
                answered_by: None,
                accepted_at: Some(receipt.accepted_at.to_rfc3339()),
            })
        );
        assert_eq!(
            host.close_input("wait-one".into()).await.unwrap(),
            RuntimeInputState::Accepted(AcceptedInput {
                payload: receipt.payload.clone(),
                note: None,
                answered_by: None,
                accepted_at: Some(receipt.accepted_at.to_rfc3339()),
            })
        );
        let replayed = PersistenceRuntimeHost::from_persistence(p, "input-root".into(), false);
        assert_eq!(
            replayed.poll_input("wait-one".into()).await.unwrap(),
            RuntimeInputState::Accepted(AcceptedInput {
                payload: receipt.payload,
                note: None,
                answered_by: None,
                accepted_at: Some(receipt.accepted_at.to_rfc3339()),
            })
        );
    }

    #[test]
    fn extract_input_actor_only_reads_safe_user_fields() {
        let user_ctx = serde_json::to_vec(&json!({
            "source": "user",
            "principal": "user-1",
            "scope": {
                "tenantId": "secret-tenant",
                "userId": "user-1",
                "name": "Alice",
                "email": "alice@example.com"
            },
            "caller_payload": {"secret": "should-never-leak"}
        }))
        .unwrap();
        assert_eq!(
            extract_input_actor(Some("user-1"), Some(&user_ctx)),
            Some(InputActor {
                id: "user-1".into(),
                name: Some("Alice".into()),
                email: Some("alice@example.com".into()),
            })
        );

        let non_user_ctx = serde_json::to_vec(&json!({
            "source": "control",
            "principal": "svc-1",
            "scope": {
                "tenantId": "secret-tenant",
                "userId": "user-1",
                "name": "Should Not Expose",
                "email": "no@example.com"
            }
        }))
        .unwrap();
        assert_eq!(
            extract_input_actor(Some("svc-1"), Some(&non_user_ctx)),
            Some(InputActor {
                id: "svc-1".into(),
                name: None,
                email: None,
            })
        );

        assert_eq!(
            extract_input_actor(Some("user-2"), None),
            Some(InputActor {
                id: "user-2".into(),
                name: None,
                email: None,
            })
        );
        assert_eq!(extract_input_actor(None, None), None);
    }

    #[tokio::test]
    async fn persistence_deadline_closes_wait_while_root_continues() {
        let (p, host) = fixture().await;
        host.register_input(descriptor(), Some(1)).await.unwrap();
        assert_eq!(
            host.poll_input("wait-one".into()).await.unwrap(),
            RuntimeInputState::Closed("expired".into())
        );
        assert_eq!(
            p.get_instance("input-root").await.unwrap().unwrap().status,
            InstanceStatus::Running
        );
        assert!(
            submit_input(
                p.input_requests().unwrap(),
                "input-tenant",
                "input-root",
                &request_id("input-root", "wait-one"),
                "late",
                &json!({"answer":"yes"})
            )
            .await
            .is_err()
        );
    }

    /// What an observer was told, in order.
    #[derive(Default)]
    struct Recording(std::sync::Mutex<Vec<String>>);

    impl runtara_core::instance_handlers::InstanceEventObserver for Recording {
        fn on_event_persisted(&self, _: Option<&str>) {}
        fn on_input_registered(&self, input: &ObservedInput<'_>) {
            self.0.lock().unwrap().push(format!(
                "open {} {} {}",
                input.tenant_id, input.instance_id, input.request_id
            ));
        }
        fn on_input_closed(&self, input: &ObservedInput<'_>, reason: InputClosure) {
            self.0.lock().unwrap().push(format!(
                "closed {} {} {} {}",
                input.tenant_id,
                input.instance_id,
                input.request_id,
                reason.as_str()
            ));
        }
    }

    async fn observed_fixture() -> (
        Arc<InMemoryPersistence>,
        PersistenceRuntimeHost,
        Arc<Recording>,
    ) {
        let (p, _) = fixture().await;
        let recording = Arc::new(Recording::default());
        let state = InstanceHandlerState::new(p.clone()).with_event_observer(recording.clone());
        let host = PersistenceRuntimeHost::new(Arc::new(state), "input-root".into(), false);
        (p, host, recording)
    }

    fn told(recording: &Recording) -> Vec<String> {
        recording.0.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn an_open_request_is_told_once_registered_and_not_on_poll() {
        let (_, host, recording) = observed_fixture().await;
        host.register_input(descriptor(), None).await.unwrap();
        host.poll_input("wait-one".into()).await.unwrap();
        assert_eq!(
            told(&recording),
            vec![format!(
                "open input-tenant input-root {}",
                request_id("input-root", "wait-one")
            )]
        );
    }

    #[tokio::test]
    async fn an_expired_request_is_told_closed_when_found_expired() {
        let (_, host, recording) = observed_fixture().await;
        host.register_input(descriptor(), Some(1)).await.unwrap();
        recording.0.lock().unwrap().clear();
        host.poll_input("wait-one".into()).await.unwrap();
        assert_eq!(
            told(&recording),
            vec![format!(
                "closed input-tenant input-root {} expired",
                request_id("input-root", "wait-one")
            )]
        );
    }

    #[tokio::test]
    async fn an_abandoned_request_is_told_closed() {
        let (_, host, recording) = observed_fixture().await;
        host.register_input(descriptor(), None).await.unwrap();
        host.close_input("wait-one".into()).await.unwrap();
        assert_eq!(
            told(&recording)[1..],
            [format!(
                "closed input-tenant input-root {} abandoned",
                request_id("input-root", "wait-one")
            )]
        );
    }

    #[tokio::test]
    async fn an_accepted_request_is_told_nothing_more() {
        let (p, host, recording) = observed_fixture().await;
        host.register_input(descriptor(), None).await.unwrap();
        submit_input(
            p.input_requests().unwrap(),
            "input-tenant",
            "input-root",
            &request_id("input-root", "wait-one"),
            "reply",
            &json!({"answer":"yes"}),
        )
        .await
        .unwrap();
        host.register_input(descriptor(), None).await.unwrap();
        host.poll_input("wait-one".into()).await.unwrap();
        host.close_input("wait-one".into()).await.unwrap();
        assert_eq!(told(&recording).len(), 1);
    }
}
