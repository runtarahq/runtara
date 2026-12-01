//! Manual release baseline for real emitted workflow artifacts, not timing gates.
use super::*;

pub(super) fn host() -> (Arc<CapturingRuntimeHost>, mpsc::Receiver<CapturedMessage>) {
    let (tx, rx) = mpsc::channel();
    let state = ServerState {
        checkpoints: Mutex::new(HashMap::new()),
        slow_item_arrivals: Mutex::new(Vec::new()),
        llm_responses: Mutex::new(Vec::new()),
        llm_requests: Mutex::new(Vec::new()),
        connection_metadata_requests: Mutex::new(Vec::new()),
        sql_responses: Mutex::new(Vec::new()),
        sql_requests: Mutex::new(Vec::new()),
        managed_inputs: Default::default(),
        input_responses: Mutex::new(Vec::new()),
        accepted_input_polls: Mutex::new(0),
    };
    (
        Arc::new(CapturingRuntimeHost {
            instance_id: "baseline".into(),
            debug_mode: false,
            sink: Mutex::new(tx),
            state: Arc::new(state),
        }),
        rx,
    )
}
