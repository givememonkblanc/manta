pub mod checkpoint;
pub mod config_loader;
pub mod db;
pub mod extensions;
pub mod paths;
pub mod reef;
pub mod state;
pub mod trajectory;

pub use checkpoint::FileCheckpointStore;
pub use config_loader::{load_global_instructions, load_runtime_config, save_global_allow_rule};
pub use db::FileSessionStore;
pub use extensions::{
    CustomCommand, SkillSummary, discover_skills, format_skills_prompt_section,
    load_custom_commands,
};
pub use paths::AppPaths;
pub use state::{
    RecentModel, SavedCredentials, UiState, load_saved_credentials, load_ui_state,
    record_model_selection, save_oauth_token, save_provider_api_key,
};

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_core::{CheckpointStore, Message, SessionStore};

    #[tokio::test]
    async fn session_and_checkpoint_roundtrip() {
        let base = std::env::temp_dir().join(format!(
            "rustcode_storage_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let sessions = FileSessionStore::new(base.join("sessions"));
        sessions
            .save_session("s1", "/tmp/repo", "First chat", &[Message::user("hi")])
            .await
            .unwrap();
        let loaded = sessions.load_session("s1").await.unwrap().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].content, "hi");

        let checkpoints = FileCheckpointStore::new(base.join("checkpoints"));
        let target = base.join("demo.txt");
        tokio::fs::write(&target, "before").await.unwrap();
        checkpoints.capture_file("t1", &target).await.unwrap();
        tokio::fs::write(&target, "after").await.unwrap();
        let restored = checkpoints.restore_turn("t1").await.unwrap();
        assert_eq!(restored, vec![target.clone()]);
        assert_eq!(tokio::fs::read_to_string(&target).await.unwrap(), "before");

        let _ = tokio::fs::remove_dir_all(&base).await;
    }
}
