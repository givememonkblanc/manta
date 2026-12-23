use rustcode_core::provider::{TURN_TRACE, remora_request};
use uuid::Uuid;

#[tokio::test]
async fn concurrent_turns_isolate_traces_and_retries_get_new_keys() {
    async fn attempt(trace: Uuid) {
        TURN_TRACE
            .scope(trace, async {
                let (first, key) = remora_request().unwrap();
                tokio::task::yield_now().await;
                let (next, retry) = remora_request().unwrap();
                assert_eq!((first, next), (trace, trace));
                assert_ne!(key, retry);
            })
            .await;
    }
    assert!(remora_request().is_none());
    tokio::join!(attempt(Uuid::new_v4()), attempt(Uuid::new_v4()));
    assert!(remora_request().is_none());
}
