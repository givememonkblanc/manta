use super::*;
use rustcode_core::{ApprovalDecision, ApprovalHandler, RiskLevel, ToolCall};
use std::sync::{Mutex as SyncMutex, OnceLock};
use tokio::sync::oneshot;

#[derive(Clone, Default)]
pub(super) struct Pending(Arc<SyncMutex<HashMap<String, oneshot::Sender<bool>>>>);

impl Pending {
    pub fn answer(&self, msg: &Value) {
        let Some(id) = msg["id"].as_str() else { return };
        if let Some(tx) = self.0.lock().unwrap().remove(id) {
            let outcome = &msg["result"]["outcome"];
            let _ = tx.send(
                msg["jsonrpc"] == "2.0"
                    && msg.get("error").is_none()
                    && outcome["outcome"] == "selected"
                    && outcome["optionId"] == "allow_once",
            );
        }
    }
    pub fn close(&self) {
        self.0.lock().unwrap().clear();
    }
}

struct Request<'a>(&'a Pending, String);
impl Drop for Request<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().remove(&self.1);
    }
}

pub(super) struct AcpApproval {
    pub session: OnceLock<String>,
    pub pending: Pending,
    pub out: mpsc::UnboundedSender<String>,
}

#[async_trait::async_trait]
impl ApprovalHandler for AcpApproval {
    async fn request_approval(
        &self,
        call: &ToolCall,
        _risk: RiskLevel,
        preview: Option<&str>,
    ) -> ApprovalDecision {
        let denied =
            ApprovalDecision::Deny("ACP permission was denied, cancelled or expired".into());
        let Some(sid) = self.session.get() else {
            return denied;
        };
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.0.lock().unwrap().insert(id.clone(), tx);
        let _request = Request(&self.pending, id.clone());
        let request = json!({
            "jsonrpc":"2.0","id":id,"method":"session/request_permission","params":{
                "sessionId":sid,
                "toolCall":{"toolCallId":call.id,"title":call.name,"kind":infer_acp_tool_kind(&call.name),
                    "rawInput":call.arguments, "status":"pending",
                    "content":[{"type":"content","content":{"type":"text","text":preview.unwrap_or_default()}}]},
                "options":[{"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
                    {"optionId":"reject_once","name":"Reject","kind":"reject_once"}]
            }
        });
        if self.out.send(request.to_string()).is_ok()
            && matches!(
                tokio::time::timeout(std::time::Duration::from_secs(120), rx).await,
                Ok(Ok(true))
            )
        {
            ApprovalDecision::AllowOnce
        } else {
            denied
        }
    }
}
