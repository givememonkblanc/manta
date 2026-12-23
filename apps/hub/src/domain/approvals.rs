//! Each response completes exactly one in-flight native chat call.
use rustcode_core::{ApprovalDecision, ApprovalHandler, RiskLevel, ToolCall};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;

#[derive(Clone, Serialize)]
pub struct Request {
    id: String,
    node: String,
    call: ToolCall,
}

type Waiting = HashMap<String, (Request, oneshot::Sender<bool>)>;

#[derive(Default, Clone)]
pub struct Approvals(Arc<Mutex<Waiting>>);

impl Approvals {
    pub fn list(&self) -> Vec<Request> {
        self.0
            .lock()
            .unwrap()
            .values()
            .map(|(r, _)| r.clone())
            .collect()
    }

    pub fn answer(&self, id: &str, allow: bool) -> bool {
        self.0
            .lock()
            .unwrap()
            .remove(id)
            .is_some_and(|(_, tx)| tx.send(allow).is_ok())
    }

    pub fn disconnect(&self, node: &str) {
        self.0.lock().unwrap().retain(|_, (r, _)| r.node != node);
    }
}

struct Pending<'a>(&'a Approvals, String);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.answer(&self.1, false);
    }
}

pub struct Operator {
    pub node: String,
    pub approvals: Approvals,
}

#[async_trait::async_trait]
impl ApprovalHandler for Operator {
    async fn request_approval(
        &self,
        call: &ToolCall,
        _: RiskLevel,
        _: Option<&str>,
    ) -> ApprovalDecision {
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        let request = Request {
            id: id.clone(),
            node: self.node.clone(),
            call: call.clone(),
        };
        self.approvals
            .0
            .lock()
            .unwrap()
            .insert(id.clone(), (request, tx));
        let _pending = Pending(&self.approvals, id);
        match tokio::time::timeout(Duration::from_secs(120), rx).await {
            Ok(Ok(true)) => ApprovalDecision::AllowOnce,
            _ => ApprovalDecision::Deny("Operator declined, disconnected or timed out".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn decisions_are_single_use_and_removed_on_cancel_or_disconnect() {
        let approvals = Approvals::default();
        let operator = Operator {
            node: "pc".into(),
            approvals: approvals.clone(),
        };
        let call = ToolCall {
            id: "same".into(),
            name: "device_type".into(),
            arguments: serde_json::json!({"text":"a"}),
        };
        for action in ["accept", "deny", "cancel", "disconnect"] {
            let pending = operator.request_approval(&call, RiskLevel::Execute, None);
            tokio::pin!(pending);
            tokio::select! { biased; _=&mut pending=>panic!("auto-approved"), _=tokio::task::yield_now()=>{} }
            let request = approvals.list().pop().unwrap();
            assert_eq!(request.call, call);
            match action {
                "cancel" => continue,
                "disconnect" => approvals.disconnect("pc"),
                other => assert!(approvals.answer(&request.id, other == "accept")),
            }
            assert!(!approvals.answer(&request.id, true));
            assert_eq!(
                pending.await == ApprovalDecision::AllowOnce,
                action == "accept"
            );
        }
        assert!(approvals.list().is_empty());
    }
}
