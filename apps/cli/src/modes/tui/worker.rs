use super::*;

pub(crate) struct NativeState {
    pub(crate) agent: Arc<AsyncMutex<Agent>>,
    pub(crate) steering: rustcode_core::SteeringHandle,
    pub(crate) provider_cfg: ProviderConfig,
    pub(crate) shared_provider: SharedProvider,
    pub(crate) session_store: Arc<dyn SessionStore>,
    pub(crate) active_rules: Vec<PermissionRule>,
    pub(crate) custom_commands: HashMap<String, CustomCommand>,
    pub(crate) skills: Vec<SkillSummary>,
}

/// Mutable state owned by the backend agent worker loop. Encapsulates the native/external
/// backend switch, active auth subprocess, and cancellation tokens so `handle_action` can
/// be tested in isolation and kept free of the giant `match` that used to live inline.
pub(crate) struct WorkerCtx {
    pub(crate) active_auth: Option<(mpsc::UnboundedSender<String>, oneshot::Sender<()>)>,
    pub(crate) native: Option<NativeState>,
    pub(crate) external: Option<Arc<ExternalAgentClient>>,
    pub(crate) active_is_external: bool,
    pub(crate) cli: Cli,
    pub(crate) runtime_cfg: RuntimeConfig,
    pub(crate) approval_handler: Arc<dyn ApprovalHandler>,
    pub(crate) workspace: PathBuf,
    pub(crate) workspace_str: String,
    pub(crate) paths: AppPaths,
    pub(crate) auto_approve: bool,
    pub(crate) worker_cancel: Arc<AsyncMutex<Option<CancellationToken>>>,
    pub(crate) last_external_reply: Arc<AsyncMutex<String>>,
    pub(crate) worker_actions: mpsc::UnboundedSender<UiAction>,
    pub(crate) worker_updates: mpsc::UnboundedSender<UiUpdate>,
    pub(crate) should_quit: bool,
}

impl WorkerCtx {
    pub(crate) async fn handle_action(&mut self, action: UiAction) {
        match action {
            UiAction::Quit => {
                if let Some((_, cancel_auth)) = self.active_auth.take() {
                    let _ = cancel_auth.send(());
                }
                if let Some(c) = self.worker_cancel.lock().await.take() {
                    c.cancel();
                }
                self.should_quit = true;
            }
            UiAction::CancelTurn => {
                if let Some(c) = self.worker_cancel.lock().await.take() {
                    c.cancel();
                }
            }
            UiAction::SteerTurn(msg) => {
                if self.active_is_external
                    && let Some(client) = &self.external
                {
                    match client.steer(&msg).await {
                        Some(Ok(())) => {
                            let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                                "Steered active turn with: {msg}"
                            )));
                        }
                        Some(Err(e)) => {
                            let _ = self
                                .worker_updates
                                .send(UiUpdate::Error(format!("Steer failed: {e:#}")));
                        }
                        None => {
                            let _ = self.worker_updates.send(UiUpdate::Notice(
                                "Mid-turn steering is supported on native and codex; press Esc to cancel on agy."
                                    .to_string(),
                            ));
                        }
                    }
                } else if let Some(nat) = &self.native {
                    nat.steering.push(msg);
                }
            }
            UiAction::ToggleMode => {
                if self.active_is_external
                    && let Some(client) = &self.external
                {
                    let next = client.mode().await.toggle();
                    match client.set_mode(next).await {
                        Ok(()) => {
                            let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                                "Switched mode to **{}**.",
                                next.as_str().to_uppercase()
                            )));
                            send_external_sync(client, self.auto_approve, &self.worker_updates)
                                .await;
                        }
                        Err(e) => {
                            let _ = self.worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                        }
                    }
                } else if let Some(nat) = &self.native {
                    let mut ag = nat.agent.lock().await;
                    let next = ag.mode().toggle();
                    ag.set_mode(next);
                    let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                        "Switched mode to **{}**.",
                        next.as_str().to_uppercase()
                    )));
                    send_sync(&ag, &nat.provider_cfg, &self.worker_updates);
                }
            }
            UiAction::OpenSessionPicker => {
                send_session_picker(
                    self.active_is_external,
                    self.external.as_ref(),
                    self.native.as_ref(),
                    &self.workspace_str,
                    false,
                    &self.worker_updates,
                )
                .await;
            }
            UiAction::ToggleSessionPickerScope(all_workspaces) => {
                send_session_picker(
                    self.active_is_external,
                    self.external.as_ref(),
                    self.native.as_ref(),
                    &self.workspace_str,
                    all_workspaces,
                    &self.worker_updates,
                )
                .await;
            }
            UiAction::ResumeSession(id) => {
                if self.active_is_external
                    && let Some(client) = &self.external
                {
                    resume_external_in_tui(
                        client,
                        &id,
                        self.auto_approve,
                        &self.worker_updates,
                    )
                    .await;
                } else if let Some(nat) = &self.native {
                    let mut ag = nat.agent.lock().await;
                    match resume_session_by_prefix(
                        &mut ag,
                        nat.session_store.as_ref(),
                        &self.workspace_str,
                        &id,
                    )
                    .await
                    {
                        Ok(Some(msg)) => {
                            let _ = self
                                .worker_updates
                                .send(UiUpdate::ReplaceHistory(ag.history().to_vec()));
                            let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                        }
                        Ok(None) => {
                            let other_ws = nat
                                .session_store
                                .list_sessions(None)
                                .await
                                .ok()
                                .and_then(|list| list.into_iter().find(|s| s.id == id));
                            if let Some(found) = other_ws {
                                let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                                    "Session `{id}` belongs to `{}`. Open it with: `manta --cwd \"{}\" resume {id}`",
                                    found.workspace, found.workspace
                                )));
                            } else {
                                let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                                    "Session `{id}` not found."
                                )));
                            }
                        }
                        Err(e) => {
                            let _ = self.worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                        }
                    }
                    send_sync(&ag, &nat.provider_cfg, &self.worker_updates);
                }
            }
            UiAction::ModelPickerSelect(picker_action) => {
                match picker_action {
                    ModelPickerAction::LoginBackend { backend } => {
                        start_in_tui_auth(
                            &mut self.active_auth,
                            &backend,
                            &self.paths,
                            &self.worker_updates,
                            &self.worker_actions,
                        );
                    }
                    ModelPickerAction::SetApiKey { provider } => {
                        let _ = self.worker_updates.send(UiUpdate::OpenApiKeyPrompt(provider));
                    }
                    ModelPickerAction::SelectNative { provider, model } => {
                        match switch_to_native_model(
                            &mut self.native,
                            &self.cli,
                            &self.runtime_cfg,
                            &self.approval_handler,
                            &self.paths,
                            &provider,
                            &model,
                        )
                        .await
                        {
                            Ok(msg) => {
                                self.active_is_external = false;
                                if let Some(nat) = &self.native {
                                    let ag = nat.agent.lock().await;
                                    let _ = record_model_selection(
                                        &self.paths,
                                        "native",
                                        &native_provider_badge(&nat.provider_cfg),
                                        &nat.provider_cfg.model,
                                    );
                                    send_sync(&ag, &nat.provider_cfg, &self.worker_updates);
                                }
                                let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                            }
                            Err(e) => {
                                let _ = self
                                    .worker_updates
                                    .send(UiUpdate::Error(format!("{e:#}")));
                            }
                        }
                    }
                    ModelPickerAction::SelectBackend { backend, model } => {
                        let Some(kind) = ExternalBackendKind::parse(&backend) else {
                            let _ = self.worker_updates.send(UiUpdate::Error(format!(
                                "Unknown backend `{backend}`."
                            )));
                            return;
                        };
                        let (current_mode, handoff) = if self.active_is_external {
                            let mode = if let Some(c) = &self.external {
                                Some(c.mode().await)
                            } else {
                                None
                            };
                            (mode, None)
                        } else if let Some(nat) = &self.native {
                            let ag = nat.agent.lock().await;
                            (Some(ag.mode()), build_handoff_context(ag.history()))
                        } else {
                            (None, None)
                        };
                        match switch_to_external_backend(
                            &mut self.external,
                            kind,
                            &model,
                            current_mode,
                            handoff,
                            &self.workspace,
                            &self.cli,
                            &self.runtime_cfg,
                            &self.approval_handler,
                            &self.worker_updates,
                        )
                        .await
                        {
                            Ok(msg) => {
                                self.active_is_external = true;
                                if let Some(client) = &self.external {
                                    let cur_model = client.current_model().await;
                                    let _ = record_model_selection(
                                        &self.paths, &backend, &backend, &cur_model,
                                    );
                                    send_external_sync(
                                        client,
                                        self.auto_approve,
                                        &self.worker_updates,
                                    )
                                    .await;
                                }
                                let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                            }
                            Err(e) => {
                                if !command_exists(&backend) {
                                    let _ = self.worker_updates.send(UiUpdate::Notice(
                                        missing_cli_install_hint(&backend),
                                    ));
                                } else {
                                    let _ = self.worker_updates.send(UiUpdate::Error(format!(
                                        "Failed to connect `{backend}`: {e:#} (run `/login {backend}` if sign-in is required)"
                                    )));
                                }
                            }
                        }
                    }
                }
            }
            UiAction::AlwaysAllowTool(tool) => {
                match rustcode_storage::save_global_allow_rule(&self.paths, &tool) {
                    Ok(added) => {
                        let rule = rustcode_core::PermissionRule {
                            tool: tool.clone(),
                            pattern: None,
                            action: rustcode_core::PermissionAction::Allow,
                        };
                        self.runtime_cfg.permissions.push(rule.clone());
                        if let Some(nat) = &mut self.native {
                            nat.active_rules.push(rule.clone());
                            let ag = Arc::clone(&nat.agent);
                            tokio::spawn(async move {
                                ag.lock().await.add_permission_rule(rule);
                            });
                        }
                        let msg = if added {
                            format!(
                                "Always allow saved for `{tool}` in `{}`.",
                                self.paths.config_file().display()
                            )
                        } else {
                            format!("`{tool}` is already permanently allowed.")
                        };
                        let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                    }
                    Err(e) => {
                        let _ = self.worker_updates.send(UiUpdate::Error(format!(
                            "Failed to save permanent allow rule for `{tool}`: {e:#}"
                        )));
                    }
                }
            }
            UiAction::SaveApiKey { provider, api_key } => {
                if let Err(e) = save_provider_api_key(&self.paths, &provider, &api_key) {
                    let _ = self.worker_updates.send(UiUpdate::Error(format!(
                        "Failed to save API key for `{provider}`: {e:#}"
                    )));
                    return;
                }
                let synced_remora =
                    crate::runtime::remora::sync_api_key_to_remora(&self.paths, &provider, &api_key)
                        .await;
                let sync_note = if synced_remora {
                    " (also synced to local Remora)"
                } else {
                    ""
                };
                let default_model = ProviderKind::from_str(&provider)
                    .map(|k| k.default_model().to_string())
                    .unwrap_or_default();
                match switch_to_native_model(
                    &mut self.native,
                    &self.cli,
                    &self.runtime_cfg,
                    &self.approval_handler,
                    &self.paths,
                    &provider,
                    &default_model,
                )
                .await
                {
                    Ok(msg) => {
                        self.active_is_external = false;
                        if let Some(nat) = &self.native {
                            let ag = nat.agent.lock().await;
                            let _ = record_model_selection(
                                &self.paths,
                                "native",
                                nat.provider_cfg.kind.as_str(),
                                &nat.provider_cfg.model,
                            );
                            send_sync(&ag, &nat.provider_cfg, &self.worker_updates);
                            let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                                "Saved API key for `{provider}`{sync_note}. {msg}"
                            )));
                            let items = build_unified_model_picker(
                                &self.paths,
                                Some(&nat.provider_cfg),
                                None,
                                false,
                            )
                            .await;
                            let _ = self.worker_updates.send(UiUpdate::OpenModelPicker(items));
                        }
                    }
                    Err(e) => {
                        let _ = self.worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                    }
                }
            }
            UiAction::AuthInput(text) => {
                if let Some((stdin_tx, _)) = &self.active_auth {
                    let _ = stdin_tx.send(text);
                    let _ = self
                        .worker_updates
                        .send(UiUpdate::AuthOutput("> (sent)".to_string()));
                }
            }
            UiAction::AuthOpenUrl(url) => match open_url_in_browser(&url) {
                Ok(tool) => {
                    let _ = self.worker_updates.send(UiUpdate::AuthStatus(format!(
                        "✓ 브라우저로 열었습니다 ({tool}) — 로그인을 완료하세요"
                    )));
                }
                Err(err) => {
                    let _ = self.worker_updates.send(UiUpdate::AuthStatus(format!(
                        "브라우저 열기 실패 ({err}) · Ctrl+Y 로 복사하세요"
                    )));
                }
            },
            UiAction::AuthCopyUrl(url) => match copy_to_clipboard(&url) {
                Ok(tool) => {
                    let _ = self.worker_updates.send(UiUpdate::AuthStatus(format!(
                        "✓ 클립보드에 복사됨 ({tool}) — 브라우저 주소창에 Ctrl+V"
                    )));
                }
                Err(err) => {
                    let _ = self
                        .worker_updates
                        .send(UiUpdate::AuthStatus(format!("복사 실패: {err}")));
                }
            },
            UiAction::AuthCancel => {
                if let Some((_, cancel_auth)) = self.active_auth.take() {
                    let _ = cancel_auth.send(());
                }
                let _ = self.worker_updates.send(UiUpdate::AuthClosed);
                let _ = self
                    .worker_updates
                    .send(UiUpdate::Notice("Cancelled sign-in.".to_string()));
            }
            UiAction::AuthFinished {
                backend,
                success,
                message,
            } => {
                self.active_auth = None;
                if !success {
                    let _ = self.worker_updates.send(UiUpdate::Error(message));
                    return;
                }
                if backend.eq_ignore_ascii_case("chatgpt") {
                    match switch_to_native_model(
                        &mut self.native,
                        &self.cli,
                        &self.runtime_cfg,
                        &self.approval_handler,
                        &self.paths,
                        "chatgpt",
                        "",
                    )
                    .await
                    {
                        Ok(msg) => {
                            self.active_is_external = false;
                            if let Some(nat) = &self.native {
                                let ag = nat.agent.lock().await;
                                let _ = record_model_selection(
                                    &self.paths,
                                    "native",
                                    "chatgpt",
                                    &nat.provider_cfg.model,
                                );
                                send_sync(&ag, &nat.provider_cfg, &self.worker_updates);
                            }
                            let _ = self
                                .worker_updates
                                .send(UiUpdate::Notice(format!("{message} {msg}")));
                        }
                        Err(e) => {
                            let _ = self.worker_updates.send(UiUpdate::Error(format!(
                                "Signed in, but switching to ChatGPT failed: {e:#}"
                            )));
                        }
                    }
                    return;
                }
                let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                    "{message} Connecting to `{backend}`..."
                )));
                let Some(kind) = ExternalBackendKind::parse(&backend) else {
                    return;
                };
                // Drop any stale client of the same backend so we reconnect with fresh credentials.
                if self.external.as_ref().is_some_and(|c| c.kind() == kind) {
                    self.external = None;
                }
                match switch_to_external_backend(
                    &mut self.external,
                    kind,
                    "",
                    None,
                    None,
                    &self.workspace,
                    &self.cli,
                    &self.runtime_cfg,
                    &self.approval_handler,
                    &self.worker_updates,
                )
                .await
                {
                    Ok(msg) => {
                        self.active_is_external = true;
                        if let Some(client) = &self.external {
                            let cur_model = client.current_model().await;
                            let _ = record_model_selection(
                                &self.paths, &backend, &backend, &cur_model,
                            );
                            send_external_sync(
                                client,
                                self.auto_approve,
                                &self.worker_updates,
                            )
                            .await;
                            let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                            let items = build_unified_model_picker(
                                &self.paths,
                                None,
                                Some(client.as_ref()),
                                false,
                            )
                            .await;
                            let _ = self.worker_updates.send(UiUpdate::OpenModelPicker(items));
                        }
                    }
                    Err(e) => {
                        let _ = self.worker_updates.send(UiUpdate::Error(format!(
                            "Signed in, but connecting `{backend}` failed: {e:#}"
                        )));
                    }
                }
            }
            UiAction::SubmitPrompt(prompt) => {
                if self.active_is_external
                    && let Some(client) = &self.external
                {
                    let tok = spawn_external_turn(
                        Arc::clone(client),
                        prompt,
                        self.workspace.clone(),
                        self.auto_approve,
                        Arc::clone(&self.last_external_reply),
                        self.worker_updates.clone(),
                    );
                    *self.worker_cancel.lock().await = Some(tok);
                } else if let Some(nat) = &self.native {
                    let ollama_up = if nat.provider_cfg.kind == ProviderKind::Ollama {
                        ollama_is_reachable(Some(&nat.provider_cfg.base_url)).await
                    } else {
                        false
                    };
                    if !native_provider_is_ready(&nat.provider_cfg, ollama_up) {
                        let items = build_unified_model_picker(
                            &self.paths,
                            Some(&nat.provider_cfg),
                            None,
                            true,
                        )
                        .await;
                        let _ = self.worker_updates.send(UiUpdate::Notice(
                            "No AI model is connected yet. Select a provider or sign in below (ChatGPT OAuth, API key, Remora, or Ollama):"
                                .to_string(),
                        ));
                        let _ = self.worker_updates.send(UiUpdate::OpenModelPicker(items));
                        let _ = self.worker_updates.send(UiUpdate::TurnEnded);
                        return;
                    }
                    let tok = spawn_native_turn(
                        Arc::clone(&nat.agent),
                        prompt,
                        nat.provider_cfg.clone(),
                        self.worker_updates.clone(),
                    );
                    *self.worker_cancel.lock().await = Some(tok);
                }
            }
            UiAction::SlashCommand(cmd) => {
                self.handle_slash_command(cmd).await;
            }
        }
    }

    async fn handle_slash_command(&mut self, cmd: String) {
        if self.active_is_external
            && let Some(client) = self.external.clone()
        {
            match execute_backend_slash_command(&cmd, &client).await {
                SlashOutcome::Exit => {
                    let _ = self.worker_updates.send(UiUpdate::Quit);
                }
                SlashOutcome::Notice(msg) => {
                    let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                }
                SlashOutcome::ClearChat(msg) => {
                    let _ = self.worker_updates.send(UiUpdate::ClearChat);
                    let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                }
                SlashOutcome::OpenModelPicker => {
                    let items = build_unified_model_picker(
                        &self.paths,
                        None,
                        Some(client.as_ref()),
                        false,
                    )
                    .await;
                    let _ = self.worker_updates.send(UiUpdate::OpenModelPicker(items));
                }
                SlashOutcome::OpenLoginPicker => {
                    let items = build_unified_model_picker(
                        &self.paths,
                        None,
                        Some(client.as_ref()),
                        true,
                    )
                    .await;
                    let _ = self.worker_updates.send(UiUpdate::OpenModelPicker(items));
                }
                SlashOutcome::OpenRemoraConsole { open_browser } => {
                    match crate::runtime::remora::open_or_copy_remora_console(
                        &self.paths,
                        open_browser,
                    )
                    .await
                    {
                        Ok(msg) => {
                            let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                        }
                        Err(err) => {
                            let _ = self.worker_updates.send(UiUpdate::Error(err));
                        }
                    }
                }
                SlashOutcome::StartAuth(backend) => {
                    start_in_tui_auth(
                        &mut self.active_auth,
                        &backend,
                        &self.paths,
                        &self.worker_updates,
                        &self.worker_actions,
                    );
                }
                SlashOutcome::PromptApiKey(provider) => {
                    let _ = self.worker_updates.send(UiUpdate::OpenApiKeyPrompt(provider));
                }
                SlashOutcome::OpenSessionPicker => {
                    send_session_picker(
                        true,
                        Some(&client),
                        None,
                        &self.workspace_str,
                        false,
                        &self.worker_updates,
                    )
                    .await;
                }
                SlashOutcome::ResumeSession(id) => {
                    resume_external_in_tui(
                        &client,
                        &id,
                        self.auto_approve,
                        &self.worker_updates,
                    )
                    .await;
                }
                SlashOutcome::CopyLastResponse => {
                    let text = self.last_external_reply.lock().await.clone();
                    match copy_to_clipboard(&text) {
                        Ok(tool) => {
                            let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                                "Copied last assistant response ({} chars) via `{tool}`.",
                                text.chars().count()
                            )));
                        }
                        Err(err) => {
                            let _ = self.worker_updates.send(UiUpdate::Error(err));
                        }
                    }
                }
                SlashOutcome::ToggleMouseCapture => {
                    let _ = self.worker_updates.send(UiUpdate::ToggleMouseCapture);
                }
                SlashOutcome::EnterChatSelect => {
                    let _ = self.worker_updates.send(UiUpdate::EnterChatSelect);
                }
                SlashOutcome::RunDoctor => {
                    let report =
                        run_doctor_report(&self.paths, &self.runtime_cfg, &self.workspace).await;
                    let _ = self.worker_updates.send(UiUpdate::Notice(report));
                }
                SlashOutcome::Error(err) => {
                    let _ = self.worker_updates.send(UiUpdate::Error(err));
                }
            }
            send_external_sync(&client, self.auto_approve, &self.worker_updates).await;
        } else if self.native.is_some() {
            self.handle_native_slash_command(&cmd).await;
        }
    }

    async fn handle_native_slash_command(&mut self, cmd: &str) {
        let Some(nat) = self.native.as_mut() else {
            return;
        };
        let cmd_lower = crate::runtime::commands::split_command_and_args(cmd)
            .0
            .to_ascii_lowercase();
        let (outcome, updated_history) = {
            let mut ag = nat.agent.lock().await;
            let before_id = ag.session_id().to_string();
            let before_len = ag.history_len();
            let mut ctx = CommandContext {
                agent: &mut ag,
                provider_cfg: &mut nat.provider_cfg,
                shared_provider: &nat.shared_provider,
                session_store: nat.session_store.as_ref(),
                workspace_str: &self.workspace_str,
                paths: &self.paths,
                active_rules: &nat.active_rules,
                custom_commands: &nat.custom_commands,
                skills: &nat.skills,
            };
            let outcome = execute_slash_command(cmd, &mut ctx).await;
            if matches!(cmd_lower.as_str(), "model" | "provider")
                && matches!(outcome, CommandOutcome::Message(_))
            {
                let _ = record_model_selection(
                    &self.paths,
                    "native",
                    &native_provider_badge(&nat.provider_cfg),
                    &nat.provider_cfg.model,
                );
            }
            let changed = ag.session_id() != before_id || ag.history_len() != before_len;
            let hist = (changed && matches!(cmd_lower.as_str(), "undo" | "redo" | "resume"))
                .then(|| ag.history().to_vec());
            send_sync(&ag, &nat.provider_cfg, &self.worker_updates);
            (outcome, hist)
        };

        if let Some(hist) = updated_history
            && !matches!(
                outcome,
                CommandOutcome::Error(_) | CommandOutcome::OpenSessionPicker
            )
        {
            let _ = self.worker_updates.send(UiUpdate::ReplaceHistory(hist));
        }

        match outcome {
            CommandOutcome::Exit => {
                let _ = self.worker_updates.send(UiUpdate::Quit);
            }
            CommandOutcome::Message(msg) => {
                let _ = self.worker_updates.send(UiUpdate::Notice(msg));
            }
            CommandOutcome::MessageWithRestoreInput {
                message,
                restore_input,
            } => {
                let _ = self.worker_updates.send(UiUpdate::Notice(message));
                if !restore_input.is_empty() {
                    let _ = self.worker_updates.send(UiUpdate::RestoreInput(restore_input));
                }
            }
            CommandOutcome::Error(err) => {
                let _ = self.worker_updates.send(UiUpdate::Error(err));
            }
            CommandOutcome::ClearChat(msg) => {
                let _ = self.worker_updates.send(UiUpdate::ClearChat);
                let _ = self.worker_updates.send(UiUpdate::Notice(msg));
            }
            CommandOutcome::OpenSessionPicker => {
                send_session_picker(
                    false,
                    None,
                    Some(nat),
                    &self.workspace_str,
                    false,
                    &self.worker_updates,
                )
                .await;
            }
            CommandOutcome::OpenModelPicker => {
                let items = build_unified_model_picker(
                    &self.paths,
                    Some(&nat.provider_cfg),
                    None,
                    false,
                )
                .await;
                let _ = self.worker_updates.send(UiUpdate::OpenModelPicker(items));
            }
            CommandOutcome::OpenLoginPicker => {
                let items = build_unified_model_picker(
                    &self.paths,
                    Some(&nat.provider_cfg),
                    None,
                    true,
                )
                .await;
                let _ = self.worker_updates.send(UiUpdate::OpenModelPicker(items));
            }
            CommandOutcome::OpenRemoraConsole { open_browser } => {
                match crate::runtime::remora::open_or_copy_remora_console(
                    &self.paths,
                    open_browser,
                )
                .await
                {
                    Ok(msg) => {
                        let _ = self.worker_updates.send(UiUpdate::Notice(msg));
                    }
                    Err(err) => {
                        let _ = self.worker_updates.send(UiUpdate::Error(err));
                    }
                }
            }
            CommandOutcome::StartAuth(backend) => {
                start_in_tui_auth(
                    &mut self.active_auth,
                    &backend,
                    &self.paths,
                    &self.worker_updates,
                    &self.worker_actions,
                );
            }
            CommandOutcome::PromptApiKey(provider) => {
                let _ = self.worker_updates.send(UiUpdate::OpenApiKeyPrompt(provider));
            }
            CommandOutcome::ToggleMouseCapture => {
                let _ = self.worker_updates.send(UiUpdate::ToggleMouseCapture);
            }
            CommandOutcome::EnterChatSelect => {
                let _ = self.worker_updates.send(UiUpdate::EnterChatSelect);
            }
            CommandOutcome::RunDoctor => {
                let report =
                    run_doctor_report(&self.paths, &self.runtime_cfg, &self.workspace).await;
                let _ = self.worker_updates.send(UiUpdate::Notice(report));
            }
            CommandOutcome::Compact => {
                let mut ag = nat.agent.lock().await;
                if ag.history_len() < 2 {
                    let _ = self.worker_updates.send(UiUpdate::Notice(
                        "Nothing to compact yet (need at least one completed turn).".to_string(),
                    ));
                    return;
                }
                let _ = self.worker_updates.send(UiUpdate::TurnStarted);
                let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
                let tx_fwd = self.worker_updates.clone();
                let fwd = tokio::spawn(async move {
                    while let Some(ev) = ev_rx.recv().await {
                        let _ = tx_fwd.send(UiUpdate::AgentEvent(ev));
                    }
                });
                let res = ag.compact(ev_tx).await;
                let _ = fwd.await;
                match res {
                    Ok(_) => {
                        let _ = self
                            .worker_updates
                            .send(UiUpdate::ReplaceHistory(ag.history().to_vec()));
                    }
                    Err(e) => {
                        let _ = self.worker_updates.send(UiUpdate::Error(format!("{e:#}")));
                    }
                }
                send_sync(&ag, &nat.provider_cfg, &self.worker_updates);
                let _ = self.worker_updates.send(UiUpdate::TurnEnded);
            }
            CommandOutcome::RunPrompt { label, prompt } => {
                let _ = self.worker_updates.send(UiUpdate::Notice(format!(
                    "Running custom command `{label}`..."
                )));
                let _ = self.worker_updates.send(UiUpdate::TurnStarted);
                let tok = spawn_native_turn(
                    Arc::clone(&nat.agent),
                    prompt,
                    nat.provider_cfg.clone(),
                    self.worker_updates.clone(),
                );
                *self.worker_cancel.lock().await = Some(tok);
            }
        }
    }
}
