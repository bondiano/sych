use std::net::TcpListener;
use std::time::Instant;

use sych_core::model::{Message, Speaker};
use sych_core::{AttemptId, TaskId};

use crate::storage::block_on;

use super::*;

#[test]
fn the_run_deadline_bounds_the_wait_and_leaves_the_charge_unknown() {
    // Accepts the connection into the backlog and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let endpoint = format!("http://{}/api/v1", listener.local_addr().expect("addr"));
    let p = OpenRouter::new(
        &endpoint,
        "sk-test-not-real".into(),
        "deepseek/deepseek-v4.1-flash",
        vec!["deepseek".into()],
        None,
    )
    .map_err(|e| e.message)
    .expect("adapter");
    let request = ModelRequest {
        attempt_id: AttemptId::new_v7(),
        task_id: TaskId::new_v7(),
        model: "deepseek/deepseek-v4.1-flash".into(),
        messages: vec![Message {
            speaker: Speaker::User,
            content: "task".into(),
        }],
        schema_name: "probe".into(),
        schema: serde_json::json!({ "type": "object" }),
        max_output_tokens: Some(100),
        deadline: Timestamp::now()
            .checked_add(Duration::from_millis(300))
            .ok(),
        reasoning_off: false,
    };
    let started = Instant::now();
    let reply = block_on(Backend::OpenRouter(p).complete(&request)).expect("runtime");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "not the 300 s transport timeout"
    );
    let error = reply.expect_err("no reply");
    assert_eq!(error.kind, ErrorKind::Timeout);
    assert!(error.dispatched, "the charge stays unknown");
    drop(listener);
}
