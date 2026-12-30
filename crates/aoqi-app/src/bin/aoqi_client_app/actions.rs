//! Complete action routing for `aoqi-client`:
//! - All `aoqi_ui::UiAction` intents
//! - `aoqi_compat::HostAction` callbacks from the Flash movie
//! - `aoqi_ipc::EngineControlCmd` messages from supervisor / CLI
//! - Live `EphemeralLoginSession` polling & DPAPI encrypted cookie persistence
//! - `AutomationHub` driver for DailyEngine, QueueScheduler, and QuickCommands

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use aoqi_auth::{account_session_path, CookieJarStore, EphemeralLoginSession, LoginState, DEFAULT_LOGIN_URL};
use aoqi_automation::{
    analyze_battle_json, build_auto_recovery_xt, build_restore_xt, DailyStepAction, ReplayStore,
};
use aoqi_cache::AssetCache;
use aoqi_compat::{HostAction, HostValue};
use aoqi_config::sanitize_account_id;
use aoqi_ipc::{EngineControlCmd, EngineEvent};
use aoqi_protocol::{
    decode_model_rules_code, encode_model_rules_code, format_mb, AccountProfileSummary,
    AutomationCommand, BattleMode, CommandPriority, EngineBackendKind, EngineState, GrindAction,
    PacketDirection, PacketRecordMode, QueueRunState, QueueStage,
};
use aoqi_telemetry::{unix_millis, LogLevel};
use aoqi_ui::theme::apply_theme;
use aoqi_ui::UiAction;
use serde_json::json;

use super::app::ClientRuntime;

const QUEUE_BATTLE_TIMEOUT: Duration = Duration::from_secs(60);

impl ClientRuntime {
    /// Process all UI actions emitted during the last `draw_aoqi_ui` frame.
    pub fn handle_ui_actions(&mut self, actions: Vec<UiAction>) {
        for action in actions {
            self.handle_single_ui_action(action);
        }
    }

    fn handle_single_ui_action(&mut self, action: UiAction) {
        match action {
            // --- Engine & Performance ---
            UiAction::ApplyPreset(preset) => {
                self.settings.apply_preset(preset);
                if let Some(engine) = self.engine.as_mut() {
                    engine.apply_preset(preset);
                }
                self.sync_cache_budget();
                self.show_toast(format!("已切换性能方案：{}", preset.label_zh()));
            }
            UiAction::SetSpeed(speed) => {
                let speed = speed.clamp(1, 10);
                self.settings.performance.speed = speed;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_speed(speed);
                }
            }
            UiAction::SetTargetFps(fps) => {
                self.settings.performance.target_fps = fps;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_target_fps(fps);
                }
            }
            UiAction::SetQuality(quality) => {
                self.settings.performance.quality = quality;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_quality(quality);
                }
            }
            UiAction::SetGraphicsBackend(backend) => {
                self.settings.performance.graphics_backend = backend;
                self.logger.log_src(
                    LogLevel::Info,
                    "gpu",
                    format!("图形渲染后端偏好已设为：{}", backend.label_zh()),
                );
                self.show_toast(format!("图形后端已设为 {}（重启生效）", backend.label_zh()));
            }
            UiAction::SetBattleMode(mode) => {
                self.apply_battle_mode(mode);
            }
            UiAction::SetSlimEffects(enabled) => {
                self.settings.performance.slim_effects = enabled;
                self.bridge.set_cookie(
                    "aoqi_slim_effects",
                    if enabled { "1" } else { "0" },
                );
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_slim_effects(enabled);
                }
                self.show_toast(if enabled {
                    "已开启精简特效模式 (跳过多通滤镜与 CAB 离屏纹理)".to_owned()
                } else {
                    "已关闭精简特效模式 (全特效滤镜)".to_owned()
                });
            }
            UiAction::SetEnhance(enabled) => {
                self.settings.display.enhance = enabled;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_enhance(enabled);
                    self.sync_stage_texture();
                }
                self.show_toast(if enabled {
                    "已开启 1080P CAS 超分锐化".to_owned()
                } else {
                    "已关闭 CAS 超分锐化".to_owned()
                });
            }
            UiAction::SetFrameInterp(mode) => {
                let mode = mode.clamp(0, 2);
                self.settings.display.frame_interp = mode;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_frame_interp(mode);
                    self.sync_stage_texture();
                }
                let label = match mode {
                    0 => "关闭插帧 (原生 25 FPS)",
                    2 => "高动态 60 帧平滑插帧",
                    _ => "丝滑 60 帧时间插帧",
                };
                self.show_toast(format!("帧率平滑模式：{label}"));
            }
            UiAction::ToggleFullscreen1080p => {
                let enabled = self.ui_app.state.fullscreen_cinema;
                self.set_fullscreen_cinema(enabled);
            }
            UiAction::SetHeadlessRenderPause(paused) => {
                self.settings.performance.headless_grind_0fps = paused;
                if !paused {
                    self.queue_auto_headless_applied = false;
                    if self.settings.performance.target_fps == 0 {
                        self.settings.performance.target_fps = 25;
                    }
                }
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_headless_render_paused(paused);
                    if !paused {
                        engine.set_target_fps(self.settings.performance.target_fps);
                        engine.set_quality(self.settings.performance.quality);
                        engine.set_background_sleep(
                            self.settings.performance.background_sleep,
                            self.settings.performance.background_fps,
                        );
                    }
                }
                self.ui_dirty = true;
                self.show_toast(if paused {
                    "已进入 0-FPS Zen 熄屏挂机模式".to_owned()
                } else {
                    "已恢复游戏画面渲染".to_owned()
                });
            }
            UiAction::SetBackgroundSleep(enabled) => {
                self.settings.performance.background_sleep = enabled;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_background_sleep(enabled, self.settings.performance.background_fps);
                }
            }
            UiAction::SetLowPowerGpu(low_power) => {
                self.settings.performance.low_power_gpu = low_power;
                self.show_toast(if low_power {
                    "已偏好低功耗核显（保存并重启客户端生效）".to_owned()
                } else {
                    "已偏好高性能独显（保存并重启客户端生效）".to_owned()
                });
            }
            UiAction::SetMuted(muted) => {
                self.settings.display.muted = muted;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_muted(muted);
                }
            }
            UiAction::SetVolume(volume) => {
                let volume = volume.clamp(0.0, 1.0);
                self.settings.display.volume = volume;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_volume(volume);
                }
            }
            UiAction::SetTopmost(topmost) => {
                self.settings.game.topmost = topmost;
                self.apply_window_topmost(topmost);
                self.show_toast(if topmost {
                    "窗口已置顶固定".to_owned()
                } else {
                    "已取消窗口置顶".to_owned()
                });
            }
            UiAction::SetTheme(theme) => {
                self.settings.display.theme = theme;
                let palette = apply_theme(self.egui_winit.egui_ctx(), theme);
                self.ui_app.state.applied_theme = Some(theme);
                self.apply_dwm_theme(palette.is_dark);
                self.ui_dirty = true;
                self.show_toast(format!("已切换主题：{}", theme.label_zh()));
            }
            UiAction::SwitchEngineBackend(backend) => {
                self.settings.engine.backend = backend;
                match backend {
                    EngineBackendKind::RustFlash => {
                        if self.engine.is_none() {
                            self.start_or_restart_engine(false);
                        }
                        self.show_toast("当前运行：纯 Rust Flash 引擎".to_owned());
                    }
                    EngineBackendKind::H5Fallback => {
                        self.show_toast(
                            "已记录 H5 备用后端偏好（可通过 aoqi-launcher 启动独立 H5 容器）"
                                .to_owned(),
                        );
                    }
                    EngineBackendKind::Mock => {
                        self.show_toast("已记录测试模拟器偏好（供 aoqi-launcher / QA 使用）".to_owned());
                    }
                }
            }
            UiAction::TriggerGcAndTrim => {
                self.trigger_gc_and_trim();
            }
            UiAction::ClearLoadingSpinner => {
                let res = match self.engine.as_mut() {
                    Some(engine) => engine.clear_loading_spinner(),
                    None => Err("游戏引擎尚未启动".to_owned()),
                };
                match res {
                    Ok(detail) => {
                        self.logger.log_src(
                            LogLevel::Info,
                            "engine",
                            format!("消除卡圈成功: {detail}"),
                        );
                        self.show_toast(format!("已消除卡圈 ({detail})"));
                    }
                    Err(err) => {
                        self.show_toast(format!("消除卡圈：{err}"));
                    }
                }
            }
            UiAction::CaptureScreenshot => {
                self.capture_user_screenshot(None);
            }
            UiAction::ReloadMovie => {
                self.reload_movie(None);
            }
            UiAction::RestartEngine => {
                self.start_or_restart_engine(true);
            }
            UiAction::StopEngine => {
                self.stop_engine();
            }
            UiAction::StartEngine => {
                if self.engine.is_none() {
                    self.start_or_restart_engine(false);
                }
            }
            UiAction::SaveSettings => {
                self.settings.normalize();
                self.hub.apply_settings(&self.settings);
                match self.settings.save(&self.paths.settings_file) {
                    Ok(()) => {
                        self.logger
                            .log_src(LogLevel::Info, "config", "用户配置已保存至 settings.toml");
                        self.show_toast("配置已保存到 settings.toml".to_owned());
                    }
                    Err(err) => {
                        self.logger
                            .log_src(LogLevel::Error, "config", format!("保存配置失败: {err}"));
                        self.show_toast(format!("保存配置失败：{err}"));
                    }
                }
            }

            // --- Login & Accounts ---
            UiAction::OpenWebLogin(url_opt) => {
                let target = url_opt
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| self.pending_login_url.clone())
                    .unwrap_or_else(|| DEFAULT_LOGIN_URL.to_owned());
                self.start_web_login(target);
            }
            UiAction::CancelWebLogin => {
                self.cancel_web_login();
            }
            UiAction::ClearSavedSession => {
                self.clear_saved_session();
            }
            UiAction::SwitchAccount(account_id) => {
                self.switch_account(account_id);
            }
            UiAction::AddAccount {
                display_name,
                notes,
            } => {
                self.add_account(display_name, notes);
            }
            UiAction::RemoveAccount(account_id) => {
                self.remove_account(&account_id);
            }
            UiAction::LaunchIsolatedAccount(account_id) => {
                self.launch_isolated_account(&account_id);
            }
            UiAction::ImportMyPuraJson(path_str) => {
                self.import_mypura_json(&path_str);
            }
            UiAction::ImportLegacyIni(path_str) => {
                self.import_legacy_ini(&path_str);
            }

            // --- Daily & Queue & Commands ---
            UiAction::StartDaily => {
                self.daily_wait_until = None;
                self.daily_event_deadline = None;
                self.hub.start_daily(self.settings.daily_preset.clone());
                self.show_toast(format!(
                    "已启动一键日常（{} 项）",
                    self.settings.daily_preset.items.len()
                ));
            }
            UiAction::PauseDaily => {
                self.hub.pause_daily();
                self.show_toast("一键日常已暂停".to_owned());
            }
            UiAction::ResumeDaily => {
                self.hub.resume_daily();
                self.show_toast("一键日常已继续".to_owned());
            }
            UiAction::CancelDaily => {
                self.daily_wait_until = None;
                self.daily_event_deadline = None;
                self.hub.cancel_daily();
                self.show_toast("一键日常已取消".to_owned());
            }
            UiAction::StartQueue => {
                self.queue_in_flight = None;
                self.queue_next_step_at = None;
                self.queue_notified_terminal = false;
                self.hub.start_queue(self.settings.queue.clone());
                self.sync_queue_headless();
                self.show_toast(format!(
                    "已启动刷关队列（{} 阶段）",
                    self.settings.queue.stages.len()
                ));
            }
            UiAction::PauseQueue => {
                self.hub.pause_queue();
                self.queue_in_flight = None;
                self.sync_queue_headless();
                self.show_toast("刷关队列已暂停".to_owned());
            }
            UiAction::ResumeQueue => {
                self.queue_notified_terminal = false;
                self.hub.resume_queue();
                self.sync_queue_headless();
                self.show_toast("刷关队列已恢复".to_owned());
            }
            UiAction::CancelQueue => {
                self.queue_in_flight = None;
                self.queue_next_step_at = None;
                self.hub.cancel_queue();
                self.sync_queue_headless();
                self.show_toast("刷关队列已停止".to_owned());
            }
            UiAction::ResetQueueProgress => {
                self.queue_in_flight = None;
                self.queue_next_step_at = None;
                self.queue_notified_terminal = false;
                self.hub.reset_queue_progress();
                self.sync_queue_headless();
                self.show_toast("刷关进度已重置回第 1 阶段".to_owned());
            }
            UiAction::ToggleRecordPacket(mode) => {
                self.ui_app.state.record_mode = mode;
                if let Some(engine) = self.engine.as_ref() {
                    engine.set_record_outbound_xt(mode != PacketRecordMode::Idle);
                }
                match mode {
                    PacketRecordMode::Idle => self.show_toast("已停止协议录制".to_owned()),
                    PacketRecordMode::NormalChallenge(i) => self.show_toast(format!(
                        "常规录制中：请在游戏内点击挑战按钮（将写入阶段 #{}）",
                        i + 1
                    )),
                    PacketRecordMode::ResetAction(i) => self.show_toast(format!(
                        "重置录制中：请在游戏内点击重置按钮（将写入阶段 #{}）",
                        i + 1
                    )),
                }
            }
            UiAction::TriggerSuicideGrind => {
                // Exact MyPura 2.0.1 safety guard
                if self.settings.game.auto_recovery {
                    self.show_toast("请先在战斗设置里关闭「自动回血」，再使用一键送死！".to_owned());
                } else {
                    let mut suicide_cfg = self.settings.queue.clone();
                    let mut st = QueueStage::new(
                        "一键送死",
                        GrindAction::Suicide,
                        "ChallengeExtensionV2/1024_1",
                    );
                    st.repeat = 1;
                    st.cooldown_ms = self.settings.queue.suicide_interval_ms.max(200);
                    suicide_cfg.stages = vec![st];
                    self.queue_in_flight = None;
                    self.queue_next_step_at = None;
                    self.queue_notified_terminal = false;
                    self.hub.start_queue(suicide_cfg);
                    self.show_toast("已启动一键送死".to_owned());
                }
            }
            UiAction::RecoverQueueCheckpoint => match self.hub.recover_queue_checkpoint(None) {
                Ok(true) => {
                    self.queue_in_flight = None;
                    self.queue_next_step_at = None;
                    self.queue_notified_terminal = false;
                    self.sync_queue_headless();
                    self.show_toast("已从检查点恢复刷关队列".to_owned());
                }
                Ok(false) => {
                    self.show_toast("未发现未完成的刷关检查点".to_owned());
                }
                Err(err) => {
                    self.logger.log_src(
                        LogLevel::Warn,
                        "queue",
                        format!("恢复检查点失败: {err}"),
                    );
                    self.show_toast(format!("恢复检查点失败：{err}"));
                }
            },
            UiAction::SubmitQuickCommand { kind, label } => {
                let cmd = AutomationCommand {
                    id: format!("quick-{}", unix_millis()),
                    kind,
                    label: label.clone(),
                    args: json!({}),
                    priority: CommandPriority::High,
                };
                self.hub.submit(cmd);
                self.show_toast(format!("快捷指令已入队：{label}"));
            }
            UiAction::SendCustomXt {
                ext,
                cmd,
                params_json,
            } => {
                self.send_custom_xt(&ext, &cmd, &params_json);
            }
            UiAction::CancelQueuedCommands => {
                let n = self.hub.cancel_queued();
                self.show_toast(format!("已清空 {n} 条排队指令"));
            }

            // --- Battle & Replays & Formations ---
            UiAction::LoadReplayFromPath(path_str) => {
                self.load_replay_from_path(&path_str);
            }
            UiAction::ImportReplayJson { name, json } => {
                self.import_replay_json(&name, &json);
            }
            UiAction::ReadLiveFormation => {
                if let Some(live) = self.hub.live_formation() {
                    let name = live.name.clone();
                    let _ = self.hub.add_formation(live);
                    self.formations = self.hub.list_formations();
                    self.show_toast(format!("已读取并保存当前游戏阵容：{name}"));
                } else if let Some(engine) = self.engine.as_ref() {
                    match engine.send_xt("PJXExtension", "2_2_10", &json!({})) {
                        Ok(()) => self.show_toast("已向服务器请求当前阵容 (2_2_10)，请稍候再次点击读取".to_owned()),
                        Err(err) => self.show_toast(format!("读取阵容失败：{err}")),
                    }
                } else {
                    self.show_toast("请先进入游戏后再读取当前阵容".to_owned());
                }
            }
            UiAction::ApplyFormation(name) => {
                if let Some((ext, cmd, params)) = self.hub.resolve_formation_apply_xt(&name) {
                    if let Some(engine) = self.engine.as_ref() {
                        match engine.send_xt(&ext, &cmd, &params) {
                            Ok(()) => self.show_toast(format!("已执行一键布阵：{name} ({ext}/{cmd})")),
                            Err(err) => self.show_toast(format!("一键布阵失败：{err}")),
                        }
                    } else {
                        self.show_toast("游戏引擎尚未启动".to_owned());
                    }
                } else {
                    self.show_toast(format!("未找到阵型「{name}」"));
                }
            }
            UiAction::ImportModelRulesCode { code, for_bag } => {
                match decode_model_rules_code(&code) {
                    Ok(rules) if !rules.is_empty() => {
                        let count = rules.len();
                        let dst = if for_bag {
                            &mut self.settings.game.bag_transmog_rules
                        } else {
                            &mut self.settings.game.model_rules
                        };
                        for r in rules {
                            if let Some(ex) = dst.iter_mut().find(|x| x.source_id == r.source_id) {
                                ex.target_id = r.target_id;
                            } else {
                                dst.push(r);
                            }
                        }
                        self.ui_app.state.model_code_input.clear();
                        self.show_toast(format!("已导入 {count} 条改模规则"));
                    }
                    Ok(_) => self.show_toast("改模码为空".to_owned()),
                    Err(err) => self.show_toast(err),
                }
            }
            UiAction::CopyModelRulesCode { for_bag } => {
                let rules = if for_bag {
                    &self.settings.game.bag_transmog_rules
                } else {
                    &self.settings.game.model_rules
                };
                if rules.is_empty() {
                    self.show_toast("当前无改模规则可分享".to_owned());
                } else {
                    let code = encode_model_rules_code(rules);
                    self.ui_app.state.model_code_input = code.clone();
                    self.egui_winit.egui_ctx().copy_text(code.clone());
                    self.show_toast(format!("改模码已复制到剪贴板：{code}"));
                }
            }
            UiAction::AddFormation(spec) => {
                let name = spec.name.clone();
                match self.hub.add_formation(spec) {
                    Ok(_) => {
                        self.formations = self.hub.list_formations();
                        self.show_toast(format!("阵型「{name}」已保存"));
                    }
                    Err(err) => {
                        self.show_toast(format!("保存阵型失败：{err}"));
                    }
                }
            }
            UiAction::RemoveFormation(name) => match self.hub.remove_formation(&name) {
                Ok(Some(_)) => {
                    self.formations = self.hub.list_formations();
                    self.show_toast(format!("已删除阵型「{name}」"));
                }
                Ok(None) => {}
                Err(err) => {
                    self.show_toast(format!("删除阵型失败：{err}"));
                }
            },
            UiAction::ExportFormations => match self.hub.export_formations_json() {
                Ok(json_text) => {
                    let out = self.paths.data_dir.join("formations_export.json");
                    match std::fs::write(&out, json_text) {
                        Ok(()) => {
                            self.logger.log_src(
                                LogLevel::Info,
                                "battle",
                                format!("阵型库已导出至 {}", out.display()),
                            );
                            self.show_toast("阵型已导出至 data/formations_export.json".to_owned());
                        }
                        Err(err) => {
                            self.show_toast(format!("导出阵型文件失败：{err}"));
                        }
                    }
                }
                Err(err) => {
                    self.show_toast(format!("导出阵型失败：{err}"));
                }
            },

            // --- Maintenance & Layout ---
            UiAction::ClearAssetCache => match self.cache.clear() {
                Ok(()) => {
                    self.logger
                        .log_src(LogLevel::Info, "cache", "用户手动清空了本地 SWF 资源缓存");
                    self.show_toast("已清空本地资源缓存".to_owned());
                }
                Err(err) => {
                    self.show_toast(format!("清空缓存失败：{err}"));
                }
            },
            UiAction::OpenConfigFolder => {
                let _ = aoqi_win32::shell_open(&self.paths.root);
            }
            UiAction::OpenLogsFolder => {
                let _ = aoqi_win32::shell_open(&self.paths.logs_dir);
            }
            UiAction::OpenReplaysFolder => {
                let _ = aoqi_win32::shell_open(&self.paths.replays_dir);
            }
            UiAction::ToggleSidebar => {
                // `aoqi-ui` already toggled `settings.display.sidebar_collapsed`.
                self.ui_dirty = true;
            }
            UiAction::ToggleCompactMode => {
                // `aoqi-ui` already toggled `ui_app.state.compact_mode`.
                self.ui_dirty = true;
            }
        }
    }

    /// Handle UI-facing host actions queued by `AoqiHostBridge` during `tick_and_render`.
    pub fn handle_host_actions(&mut self, actions: Vec<HostAction>) {
        for action in actions {
            match action {
                HostAction::OpenWebLogin { url, kind } => {
                    let target = if url.trim().is_empty() {
                        DEFAULT_LOGIN_URL.to_owned()
                    } else {
                        url
                    };
                    self.logger.log_src(
                        LogLevel::Info,
                        "auth",
                        format!("SWF 触发官方登录请求 ({kind}): {target}"),
                    );
                    self.pending_login_url = Some(target.clone());
                    self.login_status_text = format!("检测到 {kind} 登录请求，点击下方按钮安全登录");
                    self.ui_dirty = true;
                    self.broadcast_ipc(EngineEvent::WebLoginRequested { url: target, kind });
                }
                HostAction::OpenExternalOverlay { url, kind } => {
                    self.logger.log_src(
                        LogLevel::Info,
                        "host_bridge",
                        format!("SWF 请求打开外部页面 ({kind}): {url}"),
                    );
                    if !url.trim().is_empty()
                        && (url.starts_with("http://") || url.starts_with("https://"))
                    {
                        self.show_toast(format!("已记录外部页面请求 ({kind})"));
                    }
                }
                HostAction::CloseOverlay => {
                    self.pending_login_url = None;
                    self.ui_dirty = true;
                }
                HostAction::InvokeAsCallback { .. } => {}
            }
        }
    }

    /// Drain incoming commands from the optional authenticated loopback IPC server.
    pub fn drain_ipc_commands(&mut self) {
        let mut cmds = Vec::new();
        if let Some(server) = self.ipc_server.as_ref() {
            while let Some(cmd) = server.try_recv_control() {
                cmds.push(cmd);
            }
        }
        for cmd in cmds {
            match cmd {
                EngineControlCmd::Ping { seq } => {
                    self.broadcast_ipc(EngineEvent::Pong { seq });
                }
                EngineControlCmd::ApplyPreset { preset } => {
                    self.handle_single_ui_action(UiAction::ApplyPreset(preset));
                }
                EngineControlCmd::SetSpeed { speed } => {
                    self.handle_single_ui_action(UiAction::SetSpeed(speed));
                }
                EngineControlCmd::SetTargetFps { fps } => {
                    self.handle_single_ui_action(UiAction::SetTargetFps(fps));
                }
                EngineControlCmd::SetQuality { quality } => {
                    self.handle_single_ui_action(UiAction::SetQuality(quality));
                }
                EngineControlCmd::SetBattleMode { mode } => {
                    self.handle_single_ui_action(UiAction::SetBattleMode(mode));
                }
                EngineControlCmd::SetSlimEffects { enabled } => {
                    self.handle_single_ui_action(UiAction::SetSlimEffects(enabled));
                }
                EngineControlCmd::SetEnhance { enabled } => {
                    self.handle_single_ui_action(UiAction::SetEnhance(enabled));
                }
                EngineControlCmd::SetFrameInterp { mode } => {
                    self.handle_single_ui_action(UiAction::SetFrameInterp(mode));
                }
                EngineControlCmd::SetHeadlessRenderPause { paused } => {
                    self.handle_single_ui_action(UiAction::SetHeadlessRenderPause(paused));
                }
                EngineControlCmd::SetMuted { muted } => {
                    self.handle_single_ui_action(UiAction::SetMuted(muted));
                }
                EngineControlCmd::SetVolume { volume } => {
                    self.handle_single_ui_action(UiAction::SetVolume(volume));
                }
                EngineControlCmd::SetGraphicsBackend { backend } => {
                    self.handle_single_ui_action(UiAction::SetGraphicsBackend(backend));
                }
                EngineControlCmd::InjectCookies { cookies, reload } => {
                    self.cookie_jar.merge_cookies(cookies.clone());
                    let session_path =
                        account_session_path(&self.paths, &self.settings.active_account_id);
                    if let Err(err) = self.cookie_jar.save_encrypted(&session_path) {
                        self.logger.log_src(
                            LogLevel::Warn,
                            "auth",
                            format!("保存 IPC 注入的加密会话失败: {err}"),
                        );
                    }
                    self.update_active_account_session_badge();
                    if let Some(engine) = self.engine.as_mut() {
                        engine.inject_cookies(&cookies, reload);
                        if reload {
                            self.stage_texture_generation = 0;
                            self.sync_stage_texture();
                        }
                    } else {
                        self.bridge.sync_cookies(&cookies);
                    }
                }
                EngineControlCmd::InvokeAsCallback { name, args } => {
                    let host_args: Vec<HostValue> = args.iter().map(HostValue::from_json).collect();
                    if let Some(engine) = self.engine.as_mut() {
                        let _ = engine.invoke_as_callback(&name, &host_args);
                    }
                }
                EngineControlCmd::SendXt { ext, cmd, params } => {
                    let res = match self.engine.as_ref() {
                        Some(engine) => engine.send_xt(&ext, &cmd, &params),
                        None => Err(anyhow::anyhow!("引擎未启动")),
                    };
                    let (ok, message) = match res {
                        Ok(()) => (true, format!("sent {ext}.{cmd}")),
                        Err(e) => (false, e.to_string()),
                    };
                    self.broadcast_ipc(EngineEvent::CommandAck {
                        id: format!("{ext}.{cmd}"),
                        ok,
                        message,
                    });
                }
                EngineControlCmd::TriggerGcAndTrim => {
                    self.trigger_gc_and_trim();
                }
                EngineControlCmd::CaptureScreenshot { save_path } => {
                    let explicit = save_path.map(PathBuf::from);
                    self.capture_user_screenshot(explicit);
                }
                EngineControlCmd::ReloadMovie { url } => {
                    self.reload_movie(url);
                }
                EngineControlCmd::Shutdown => {
                    self.logger
                        .log_src(LogLevel::Info, "ipc", "收到 IPC Shutdown 指令，准备安全退出");
                    self.shutdown_requested = true;
                }
            }
        }
    }

    /// Poll an active [`EphemeralLoginSession`], persisting encrypted DPAPI cookies
    /// and injecting them into the engine as soon as login succeeds.
    pub fn poll_web_login(&mut self) {
        let Some(state) = self.login_session.as_ref().map(EphemeralLoginSession::state) else {
            return;
        };

        match state {
            LoginState::Idle => {}
            LoginState::Launching => {
                self.login_status_text = "正在启动一次性隔离安全登录窗口...".to_owned();
            }
            LoginState::WaitingUserLogin { browser, .. } => {
                self.login_status_text =
                    format!("等待在 {browser} 中完成百田/QQ/微信登录（完成后自动销毁浏览器）...");
            }
            LoginState::Succeeded { cookie_count } => {
                let captured = self
                    .login_session
                    .as_ref()
                    .and_then(EphemeralLoginSession::take_captured_cookies)
                    .unwrap_or_default();
                self.login_session = None;
                self.pending_login_url = None;

                self.cookie_jar.merge_cookies(captured.clone());
                let session_path =
                    account_session_path(&self.paths, &self.settings.active_account_id);
                if let Err(err) = self.cookie_jar.save_encrypted(&session_path) {
                    self.logger.log_src(
                        LogLevel::Error,
                        "auth",
                        format!("保存 DPAPI 加密会话失败: {err}"),
                    );
                }
                self.update_active_account_session_badge();

                if let Some(engine) = self.engine.as_mut() {
                    engine.inject_cookies(&captured, true);
                    self.stage_texture_generation = 0;
                    self.sync_stage_texture();
                } else {
                    self.bridge.sync_cookies(&captured);
                }

                self.login_status_text =
                    format!("官方登录成功，已 DPAPI 加密保存 {cookie_count} 条会话凭据");
                self.logger.log_src(
                    LogLevel::Info,
                    "auth",
                    format!("一次性登录完成，已加密保存 {cookie_count} 条会话并重载游戏"),
                );
                self.show_toast(format!("登录成功！已加密保存 {cookie_count} 条会话"));
                self.ui_dirty = true;
            }
            LoginState::Cancelled => {
                self.login_session = None;
                self.login_status_text = "官方登录已取消，临时浏览器进程已销毁".to_owned();
                self.show_toast("官方登录已取消".to_owned());
                self.ui_dirty = true;
            }
            LoginState::Failed(err) => {
                self.login_session = None;
                self.login_status_text = format!("登录失败：{err}");
                self.logger
                    .log_src(LogLevel::Warn, "auth", format!("官方登录失败: {err}"));
                self.show_toast(format!("登录失败：{err}"));
                self.ui_dirty = true;
            }
        }
    }

    /// Drain newly observed SmartFox/Xt packets from the `PacketTap` channel
    /// (forwarding to IPC, refreshing saved replays on battle packets, and
    /// advancing the grind queue on battle completion).
    pub fn drain_observed_packets(&mut self) {
        let mut saw_battle = false;
        let mut count = 0usize;
        while let Ok(pkt) = self.packet_rx.try_recv() {
            count += 1;
            let important_ext = matches!(
                pkt.ext.as_str(),
                "TaskExtension"
                    | "TimelinessActExtension"
                    | "MailBoxExtension"
                    | "ArenaExtension"
                    | "SignInExtension"
                    | "DailyTaskExtension"
                    | "ChallengeExtensionV2"
                    | "RobMedalArenaExtension"
                    | "UserExtension"
            ) || matches!(
                pkt.cmd.as_str(),
                "6_0" | "6_2" | "6_4" | "6_8" | "62_1" | "62_2" | "62_5" | "16_24_A" | "1019_1_0" | "39_0" | "67_1" | "1008_20170623_dt_0"
            );
            if important_ext || self.hub.world_snapshot().tasks.is_empty() || count <= 4 {
                self.logger.log_src(
                    if important_ext {
                        LogLevel::Info
                    } else {
                        LogLevel::Debug
                    },
                    "packet_tap",
                    format!(
                        "{:?} {}/{} -> {}",
                        pkt.direction,
                        pkt.ext,
                        pkt.cmd,
                        pkt.raw_preview.chars().take(140).collect::<String>()
                    ),
                );
            }
            // Live packet recorder ("录制常规 / 录制重置"): captures real outbound gameplay Xt!
            if pkt.direction == PacketDirection::Outbound
                && self.ui_app.state.record_mode != PacketRecordMode::Idle
                && !pkt.ext.is_empty()
                && !pkt.cmd.is_empty()
                && !matches!(pkt.cmd.as_str(), "ping" | "heartbeat" | "keepAlive" | "2_0_1")
            {
                match self.ui_app.state.record_mode {
                    PacketRecordMode::NormalChallenge(stage_idx) => {
                        if let Some(stage) = self.settings.queue.stages.get_mut(stage_idx) {
                            stage.recorded_ext = Some(pkt.ext.clone());
                            stage.recorded_cmd = Some(pkt.cmd.clone());
                            stage.recorded_params = Some(pkt.params.clone());
                            stage.target_code = format!("{}/{}", pkt.ext, pkt.cmd);
                            self.show_toast(format!(
                                "已录制常规指令写入 #{}: {}/{}",
                                stage_idx + 1,
                                pkt.ext,
                                pkt.cmd
                            ));
                        }
                        self.ui_app.state.record_mode = PacketRecordMode::Idle;
                        if let Some(engine) = self.engine.as_ref() {
                            engine.set_record_outbound_xt(false);
                        }
                    }
                    PacketRecordMode::ResetAction(stage_idx) => {
                        if let Some(stage) = self.settings.queue.stages.get_mut(stage_idx) {
                            stage.reset_ext = Some(pkt.ext.clone());
                            stage.reset_cmd = Some(pkt.cmd.clone());
                            stage.reset_params = Some(pkt.params.clone());
                            self.show_toast(format!(
                                "已录制重置指令写入 #{}: {}/{}",
                                stage_idx + 1,
                                pkt.ext,
                                pkt.cmd
                            ));
                        }
                        self.ui_app.state.record_mode = PacketRecordMode::Idle;
                        if let Some(engine) = self.engine.as_ref() {
                            engine.set_record_outbound_xt(false);
                        }
                    }
                    PacketRecordMode::Idle => {}
                }
            }

            if pkt.cmd == "1019_1_0" {
                saw_battle = true;
                if let Ok(raw_json) = serde_json::to_string(&pkt.params) {
                    if let Ok(summary) = analyze_battle_json(&raw_json) {
                        // Auto-persist every live battle replay so Battle Inspector has full history.
                        let _ = self.hub.save_replay(summary.battle_id, &raw_json);
                        if let Some((dir, _)) = self.queue_in_flight.take() {
                            self.hub.on_queue_battle_summary(&summary, &[]);
                            self.queue_next_step_at =
                                Some(Instant::now() + Duration::from_millis(dir.cooldown_ms));
                        }
                        // Trigger MyPura post-battle auto-recovery / hospital heal when enabled.
                        if let Some(engine) = self.engine.as_ref() {
                            if self.settings.game.auto_recovery || self.settings.queue.hospital_heal
                            {
                                let (ext, cmd, params) = build_auto_recovery_xt();
                                let _ = engine.send_xt(&ext, &cmd, &params);
                            }
                            if self.settings.game.restore {
                                let (ext, cmd, params) = build_restore_xt();
                                let _ = engine.send_xt(&ext, &cmd, &params);
                            }
                        }
                        self.broadcast_ipc(EngineEvent::BattleCaptured {
                            summary,
                            raw_json,
                        });
                    }
                }
            }
            self.broadcast_ipc(EngineEvent::PacketObserved(pkt));
        }

        if count > 0 {
            self.ui_dirty = true;
        }
        if saw_battle {
            self.refresh_saved_replays();
        }
    }

    /// Drive `AutomationHub` (DailyEngine, QueueScheduler, and QuickCommands).
    pub fn drive_automation(&mut self, now: Instant) {
        let has_engine = self.engine.is_some();
        let has_socket = self
            .engine
            .as_ref()
            .is_some_and(|e| e.has_active_socket());
        self.hub
            .set_connection_state(has_engine, has_engine, has_socket, has_socket);

        // 1. Drive quick priority commands (`hub.pop_next()`).
        while let Some(cmd) = self.hub.pop_next() {
            let (ok, summary) = self.execute_quick_command(&cmd);
            self.hub.record_result(cmd.label, ok, summary);
            self.ui_dirty = true;
        }

        // 2. Drive DailyEngine state machine.
        if let Some(deadline) = self.daily_wait_until {
            if now >= deadline {
                self.daily_wait_until = None;
                self.hub.on_daily_action_result(true, "步骤延时完成");
            }
        }
        if let Some(deadline) = self.daily_event_deadline {
            if now >= deadline {
                self.daily_event_deadline = None;
                self.hub.on_daily_action_result(false, "等待协议响应超时");
            }
        }

        if let Some((_item, action)) = self.hub.next_daily_action() {
            self.daily_wait_until = None;
            self.daily_event_deadline = None;
            match action {
                DailyStepAction::SendXt { ext, cmd, params } => {
                    let res = match self.engine.as_ref() {
                        Some(engine) => engine.send_xt(&ext, &cmd, &params),
                        None => Err(anyhow::anyhow!("引擎未运行")),
                    };
                    match res {
                        Ok(()) => self
                            .hub
                            .on_daily_action_result(true, format!("已发送 {ext}.{cmd}")),
                        Err(err) => self.hub.on_daily_action_result(false, err.to_string()),
                    }
                }
                DailyStepAction::InvokeBridge { command, args } => {
                    if let Some(engine) = self.engine.as_mut() {
                        let payload = format!("{command}#{args}");
                        let _ = engine
                            .invoke_as_callback("callASFromJS", &[HostValue::String(payload)]);
                        self.hub
                            .on_daily_action_result(true, format!("已触发桥接 {command}"));
                    } else {
                        self.hub
                            .on_daily_action_result(false, "引擎未运行，无法调用桥接");
                    }
                }
                DailyStepAction::WaitEvent { timeout_ms, .. } => {
                    self.daily_event_deadline =
                        Some(now + Duration::from_millis(timeout_ms.max(500)));
                }
                DailyStepAction::DelayMs(ms) => {
                    self.daily_wait_until = Some(now + Duration::from_millis(ms));
                }
            }
            self.ui_dirty = true;
        }

        // 3. Drive QueueScheduler state machine.
        self.sync_queue_headless();

        if let Some((ref dir, started_at)) = self.queue_in_flight {
            if now.duration_since(started_at) >= QUEUE_BATTLE_TIMEOUT {
                let cooldown = dir.cooldown_ms;
                self.queue_in_flight = None;
                self.hub.on_queue_step_failed("等待战斗结算超时");
                self.queue_next_step_at = Some(now + Duration::from_millis(cooldown.max(500)));
                self.ui_dirty = true;
            }
        }

        if self.queue_in_flight.is_none()
            && self.queue_next_step_at.map_or(true, |ready| now >= ready)
        {
            // Heartbeat watchdog: avoid dispatching blind commands if socket went completely silent > 90s.
            let now_ms = unix_millis();
            if self.hub.queue_snapshot().state == QueueRunState::Running
                && self.hub.is_connection_stale(now_ms, 90_000)
            {
                self.hub.pause_queue();
                self.logger.log_src(
                    LogLevel::Warn,
                    "queue",
                    "超过 90 秒未检测到服务器心跳包，已安全暂停刷关队列并保留检查点",
                );
                self.show_toast("连接心跳超时，已安全暂停刷关队列".to_owned());
                self.ui_dirty = true;
            } else if let Some(dir) = self.hub.step_queue() {
                // Pre-apply configured formation if stage specifies one.
                if let Some(ref form_name) = dir.formation_name {
                    if let Some((f_ext, f_cmd, f_params)) =
                        self.hub.resolve_formation_apply_xt(form_name)
                    {
                        if let Some(engine) = self.engine.as_ref() {
                            let _ = engine.send_xt(&f_ext, &f_cmd, &f_params);
                        }
                    }
                }
                let (ext, cmd_name, params) = dir.resolve_xt_command();
                let send_res = match self.engine.as_ref() {
                    Some(engine) => engine.send_xt(&ext, &cmd_name, &params),
                    None => Err(anyhow::anyhow!("引擎未运行")),
                };
                match send_res {
                    Ok(()) => {
                        self.queue_in_flight = Some((dir, now));
                    }
                    Err(err) => {
                        let cooldown = dir.cooldown_ms;
                        self.hub.on_queue_step_failed(err.to_string());
                        self.queue_next_step_at =
                            Some(now + Duration::from_millis(cooldown.max(500)));
                    }
                }
                self.ui_dirty = true;
            }
        }

        // Fire Windows desktop notification & SAPI voice once when queue reaches Completed/Failed.
        let q_snap = self.hub.queue_snapshot();
        if matches!(q_snap.state, QueueRunState::Completed | QueueRunState::Failed)
            && !self.queue_notified_terminal
        {
            self.queue_notified_terminal = true;
            let summary = format!(
                "刷关队列{}：{}（共 {} 场，胜 {} 场）",
                q_snap.state.label_zh(),
                q_snap.last_message,
                q_snap.total_runs,
                q_snap.total_wins
            );
            if self.hub.should_notify_queue() {
                aoqi_win32::notify_desktop("奥奇传说 · 刷关队列", &summary);
            }
            if self.hub.should_speak_queue() {
                aoqi_win32::speak_async(&summary);
            }
            self.show_toast(summary);
            self.ui_dirty = true;
        }
    }

    fn execute_quick_command(&self, cmd: &AutomationCommand) -> (bool, String) {
        let Some(engine) = self.engine.as_ref() else {
            return (false, "引擎未启动".to_owned());
        };

        let (ext, xt_cmd, params) = match cmd.kind.as_str() {
            "daily.rewards" => (
                "TimelinessActExtension",
                "1008_20170623_dt_1",
                json!({ "claim_all": true }),
            ),
            "daily.tree" => ("FarmExtension", "3_4_1", json!({ "op": "harvest" })),
            "daily.sign" => ("SignInExtension", "39_1", json!({})),
            "mail.claim_all" => (
                "MailBoxExtension",
                "62_5",
                json!({ "claim_all": true }),
            ),
            "task.refresh" => ("TaskExtension", "6_0", json!({})),
            "arena.refresh" => ("ArenaExtension", "16_24_A", json!({})),
            _ => {
                if let (Some(ext), Some(c)) = (
                    cmd.args.get("ext").and_then(|v| v.as_str()),
                    cmd.args.get("cmd").and_then(|v| v.as_str()),
                ) {
                    let p = cmd.args.get("params").cloned().unwrap_or_else(|| json!({}));
                    return match engine.send_xt(ext, c, &p) {
                        Ok(()) => (true, format!("已发送 {ext}.{c}")),
                        Err(err) => (false, err.to_string()),
                    };
                }
                return (false, format!("未知快捷指令: {}", cmd.kind));
            }
        };

        match engine.send_xt(ext, xt_cmd, &params) {
            Ok(()) => (true, format!("已发送 {ext}.{xt_cmd}")),
            Err(err) => (false, err.to_string()),
        }
    }

    fn apply_battle_mode(&mut self, mode: BattleMode) {
        self.settings.game.battle_mode = mode;
        self.bridge
            .set_cookie("aoqi_battle_mode", mode.as_u8().to_string());
        let avm_note = if let Some(engine) = self.engine.as_mut() {
            match engine.apply_battle_mode(mode.as_u8()) {
                Ok(note) => {
                    self.battle_mode_synced_live = true;
                    format!(" ({note})")
                }
                Err(_) => String::new(),
            }
        } else {
            String::new()
        };
        self.logger.log_src(
            LogLevel::Info,
            "battle",
            format!("已切换战斗模式：{}{} ", mode.label_zh(), avm_note),
        );
        self.show_toast(format!("战斗模式：{}{}", mode.label_zh(), avm_note));
    }

    pub fn trigger_gc_and_trim(&mut self) {
        if let Some(engine) = self.engine.as_mut() {
            engine.trigger_gc();
        }
        let _ = aoqi_win32::trim_current_process_working_set();
        self.sample_telemetry_now();
        let priv_mb = format_mb(self.latest_telemetry.memory.private_bytes);
        self.logger.log_src(
            LogLevel::Info,
            "memory",
            format!("已触发 AVM2 GC 与工作集整理，当前私有内存 {priv_mb} MB"),
        );
        self.show_toast(format!("已整理内存并触发 GC（当前 {priv_mb} MB）"));
    }

    fn capture_user_screenshot(&mut self, explicit_path: Option<PathBuf>) {
        let save_path = explicit_path.unwrap_or_else(|| {
            self.paths
                .logs_dir
                .join("screenshots")
                .join(format!("aoqi_{}.png", unix_millis()))
        });

        let result = if let Some(engine) = self.engine.as_mut() {
            engine
                .capture_screenshot_png(Some(&save_path))
                .map(|(w, h, bytes)| (w, h, bytes.len()))
        } else {
            Err(anyhow::anyhow!("引擎未运行"))
        };

        match result {
            Ok((w, h, byte_len)) => {
                let path_str = save_path.display().to_string();
                let name = save_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("screenshot.png");
                self.logger.log_src(
                    LogLevel::Info,
                    "screenshot",
                    format!("截图已保存 ({w}x{h}, {byte_len} bytes): {path_str}"),
                );
                self.broadcast_ipc(EngineEvent::ScreenshotSaved {
                    path: path_str,
                    width: w,
                    height: h,
                    bytes: byte_len,
                });
                self.show_toast(format!("截图已保存：screenshots/{name}"));
            }
            Err(err) => {
                self.logger
                    .log_src(LogLevel::Warn, "screenshot", format!("截图失败: {err}"));
                self.show_toast(format!("截图失败：{err}"));
            }
        }
    }

    fn reload_movie(&mut self, url_override: Option<String>) {
        let Some(engine) = self.engine.as_mut() else {
            self.start_or_restart_engine(false);
            return;
        };
        match engine.try_reload_movie(url_override) {
            Ok(()) => {
                self.stage_texture_generation = 0;
                self.sync_stage_texture();
                self.show_toast("已重载游戏 SWF 舞台".to_owned());
            }
            Err(err) => {
                self.logger
                    .log_src(LogLevel::Error, "engine", format!("重载 SWF 失败: {err}"));
                self.show_toast(format!("重载失败：{err}"));
            }
        }
    }

    fn start_web_login(&mut self, url: String) {
        if let Some(mut old) = self.login_session.take() {
            old.cancel();
        }
        let preferred = if self.settings.engine.browser_path.trim().is_empty() {
            None
        } else {
            Some(self.settings.engine.browser_path.as_str())
        };
        let tmp_root = self.paths.data_dir.join("login_tmp");
        match EphemeralLoginSession::start(&url, preferred, &tmp_root) {
            Ok(session) => {
                self.pending_login_url = Some(url);
                self.login_status_text = "正在打开一次性安全登录窗口...".to_owned();
                self.login_session = Some(session);
                self.show_toast("已打开一次性官方登录窗口（登完自动关闭释放内存）".to_owned());
            }
            Err(err) => {
                self.login_status_text = format!("无法启动登录窗口：{err}");
                self.logger
                    .log_src(LogLevel::Error, "auth", format!("启动一次性登录失败: {err}"));
                self.show_toast(format!("无法启动登录窗口：{err}"));
            }
        }
        self.ui_dirty = true;
    }

    fn cancel_web_login(&mut self) {
        if let Some(mut session) = self.login_session.take() {
            session.cancel();
        }
        self.pending_login_url = None;
        self.login_status_text = "已取消登录".to_owned();
        self.show_toast("已关闭登录请求".to_owned());
        self.ui_dirty = true;
    }

    fn clear_saved_session(&mut self) {
        let session_path = account_session_path(&self.paths, &self.settings.active_account_id);
        match self.cookie_jar.clear_and_delete(&session_path) {
            Ok(()) => {
                for key in [
                    "btst_f_sessionstr",
                    "btst_uuid",
                    "aq_qq_login_sid",
                    "btst_f_uid",
                    "btst_token",
                ] {
                    self.bridge.remove_cookie(key);
                }
                self.update_active_account_session_badge();
                self.logger
                    .log_src(LogLevel::Info, "auth", "已清除当前账号的 DPAPI 加密会话");
                self.show_toast("已清除当前账号的加密登录会话".to_owned());
            }
            Err(err) => {
                self.show_toast(format!("清除会话失败：{err}"));
            }
        }
    }

    fn switch_account(&mut self, account_id: String) {
        let target_id = sanitize_account_id(&account_id);
        if !self.settings.accounts.iter().any(|a| a.id == target_id) {
            self.show_toast(format!("未找到账号配置：{target_id}"));
            return;
        }
        self.settings.active_account_id = target_id.clone();

        // Cancel any in-flight login tied to the previous account.
        if let Some(mut session) = self.login_session.take() {
            session.cancel();
        }
        self.pending_login_url = None;

        // Swap per-account DPAPI cookie jar and bounded asset cache.
        let session_path = account_session_path(&self.paths, &target_id);
        self.cookie_jar = CookieJarStore::load_encrypted(&session_path).unwrap_or_default();

        let cache_dir = self.paths.account_cache_dir(&target_id);
        let cache_bytes = self.settings.cache_max_mb.saturating_mul(1024 * 1024);
        if let Ok(new_cache) = AssetCache::open(cache_dir, cache_bytes) {
            let _ = self.cache.flush_index();
            self.cache = new_cache;
            self.bridge = aoqi_compat::AoqiHostBridge::with_urls(
                &self.settings.engine.referer,
                &self.settings.engine.base_url,
                self.cache.clone(),
                self.logger.clone(),
            );
            if !self.cookie_jar.is_empty() {
                self.bridge.sync_cookies(self.cookie_jar.all_cookies());
            }
        }

        self.update_active_account_session_badge();
        if let Some(acc) = self.settings.accounts.iter_mut().find(|a| a.id == target_id) {
            acc.last_used_ms = unix_millis();
        }
        let _ = self.settings.save(&self.paths.settings_file);

        self.start_or_restart_engine(true);
        self.show_toast(format!("已切换至独立账号容器：{target_id}"));
    }

    fn add_account(&mut self, display_name: String, notes: String) {
        let base_id = sanitize_account_id(&display_name);
        let mut candidate = if base_id == "default" {
            format!("acc_{}", self.settings.accounts.len() + 1)
        } else {
            base_id
        };
        let mut suffix = 2u32;
        while self.settings.accounts.iter().any(|a| a.id == candidate) {
            candidate = format!("{candidate}_{suffix}");
            suffix += 1;
        }

        let summary = AccountProfileSummary {
            id: candidate.clone(),
            display_name: display_name.clone(),
            notes,
            has_saved_session: false,
            last_used_ms: unix_millis(),
            preferred_preset: self.settings.performance.preset,
        };
        self.settings.accounts.push(summary);
        let _ = self.settings.save(&self.paths.settings_file);
        self.logger.log_src(
            LogLevel::Info,
            "account",
            format!("已新建独立账号容器：{display_name} ({candidate})"),
        );
        self.show_toast(format!("已创建账号「{display_name}」"));
    }

    fn remove_account(&mut self, account_id: &str) {
        if account_id == "default" {
            self.show_toast("默认账号不可删除".to_owned());
            return;
        }
        let was_active = self.settings.active_account_id == account_id;
        self.settings.accounts.retain(|a| a.id != account_id);
        let _ = self.settings.save(&self.paths.settings_file);
        if was_active {
            self.switch_account("default".to_owned());
        } else {
            self.show_toast(format!("已移除账号：{account_id}"));
        }
    }

    fn launch_isolated_account(&mut self, account_id: &str) {
        let target_id = sanitize_account_id(account_id);
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(err) => {
                self.show_toast(format!("无法定位客户端程序：{err}"));
                return;
            }
        };

        let spawn_res = Command::new(&exe)
            .arg("--root")
            .arg(&self.paths.root)
            .arg("--account")
            .arg(&target_id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();

        match spawn_res {
            Ok(child) => {
                self.logger.log_src(
                    LogLevel::Info,
                    "account",
                    format!("已独立多开账号 {target_id} (PID={})", child.id()),
                );
                self.show_toast(format!("已为账号 {target_id} 启动独立新窗口"));
            }
            Err(err) => {
                self.show_toast(format!("多开启动失败：{err}"));
            }
        }
    }

    fn import_mypura_json(&mut self, path_str: &str) {
        let resolved = self.paths.resolve_path(path_str);
        match std::fs::read_to_string(&resolved) {
            Ok(text) => match self.settings.import_mypura_json(&text) {
                Ok(groups) => {
                    self.settings.normalize();
                    self.apply_settings_to_runtime();
                    let _ = self.settings.save(&self.paths.settings_file);
                    self.show_toast(format!("已成功导入 MyPura 配置（共 {groups} 组）"));
                }
                Err(err) => {
                    self.show_toast(format!("MyPura JSON 解析失败：{err}"));
                }
            },
            Err(err) => {
                self.show_toast(format!("读取文件失败：{err}"));
            }
        }
    }

    fn import_legacy_ini(&mut self, path_str: &str) {
        let resolved = self.paths.resolve_path(path_str);
        match std::fs::read_to_string(&resolved) {
            Ok(text) => {
                self.settings.import_legacy_ini(&text);
                self.settings.normalize();
                self.apply_settings_to_runtime();
                let _ = self.settings.save(&self.paths.settings_file);
                self.show_toast("已导入旧版 config.ini 配置并保存".to_owned());
            }
            Err(err) => {
                self.show_toast(format!("读取 INI 失败：{err}"));
            }
        }
    }

    fn send_custom_xt(&mut self, ext: &str, cmd: &str, params_json: &str) {
        let params: serde_json::Value = match serde_json::from_str(params_json) {
            Ok(val) => val,
            Err(err) => {
                self.show_toast(format!("Xt JSON 参数无效：{err}"));
                return;
            }
        };
        let res = match self.engine.as_ref() {
            Some(engine) => engine.send_xt(ext, cmd, &params),
            None => Err(anyhow::anyhow!("引擎未启动")),
        };
        match res {
            Ok(()) => {
                self.logger.log_src(
                    LogLevel::Info,
                    "xt",
                    format!("手动发送 Xt 指令成功：{ext}.{cmd}"),
                );
                self.show_toast(format!("已发送 {ext}.{cmd}"));
            }
            Err(err) => {
                self.show_toast(format!("发送 Xt 失败：{err}"));
            }
        }
    }

    fn load_replay_from_path(&mut self, path_str: &str) {
        let resolved = self.paths.resolve_path(path_str);
        match self.hub.import_replay_file(&resolved) {
            Ok((_, summary)) => {
                let bid = summary.battle_id;
                self.refresh_saved_replays();
                if let Some(pos) = self.saved_replays.iter().position(|r| r.battle_id == bid) {
                    self.ui_app.state.selected_replay_index = pos;
                } else {
                    self.saved_replays.insert(0, summary);
                    self.ui_app.state.selected_replay_index = 0;
                }
                self.show_toast(format!("已加载战报 #{bid}"));
            }
            Err(import_err) => match ReplayStore::summarize_file(&resolved) {
                Ok(summary) => {
                    let bid = summary.battle_id;
                    self.saved_replays.insert(0, summary);
                    self.ui_app.state.selected_replay_index = 0;
                    self.show_toast(format!("已只读解析战报 #{bid}"));
                }
                Err(_) => {
                    self.show_toast(format!("加载战报失败：{import_err}"));
                }
            },
        }
    }

    fn import_replay_json(&mut self, _name: &str, json_text: &str) {
        match analyze_battle_json(json_text) {
            Ok(summary) => {
                let bid = summary.battle_id;
                let _ = self.hub.save_replay(bid, json_text);
                self.refresh_saved_replays();
                if let Some(pos) = self.saved_replays.iter().position(|r| r.battle_id == bid) {
                    self.ui_app.state.selected_replay_index = pos;
                } else {
                    self.saved_replays.insert(0, summary);
                    self.ui_app.state.selected_replay_index = 0;
                }
                self.ui_app.state.replay_json_input.clear();
                self.ui_app.state.show_replay_json_import = false;
                self.show_toast(format!("已解析并导入战报 #{bid}"));
            }
            Err(err) => {
                self.show_toast(format!("战报 JSON 解析失败：{err}"));
            }
        }
    }

    fn sync_queue_headless(&mut self) {
        if self.hub.should_request_headless() {
            if !self.queue_auto_headless_applied {
                self.queue_prev_headless = self.settings.performance.headless_grind_0fps;
                self.queue_auto_headless_applied = true;
                self.settings.performance.headless_grind_0fps = true;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_headless_render_paused(true);
                }
                self.ui_dirty = true;
            }
        } else if self.queue_auto_headless_applied {
            self.queue_auto_headless_applied = false;
            self.settings.performance.headless_grind_0fps = self.queue_prev_headless;
            if let Some(engine) = self.engine.as_mut() {
                engine.set_headless_render_paused(self.queue_prev_headless);
            }
            self.ui_dirty = true;
        }
    }

    pub fn apply_settings_to_runtime(&mut self) {
        let palette = apply_theme(self.egui_winit.egui_ctx(), self.settings.display.theme);
        self.ui_app.state.applied_theme = Some(self.settings.display.theme);
        self.apply_dwm_theme(palette.is_dark);
        self.apply_window_topmost(self.settings.game.topmost);
        self.hub.apply_settings(&self.settings);
        self.sync_cache_budget();

        if let Some(engine) = self.engine.as_mut() {
            engine.set_speed(self.settings.performance.speed);
            engine.set_target_fps(self.settings.performance.target_fps);
            engine.set_quality(self.settings.performance.quality);
            engine.set_enhance(self.settings.display.enhance);
            engine.set_frame_interp(self.settings.display.frame_interp);
            engine.set_headless_render_paused(self.settings.performance.headless_grind_0fps);
            engine.set_background_sleep(
                self.settings.performance.background_sleep,
                self.settings.performance.background_fps,
            );
            engine.set_muted(self.settings.display.muted);
            engine.set_volume(self.settings.display.volume);
            let _ = engine.apply_battle_mode(self.settings.game.battle_mode.as_u8());
        }
    }

    pub fn stop_engine(&mut self) {
        self.engine = None;
        if let Some(id) = self.stage_texture_id.take() {
            self.egui_renderer.free_texture(&id);
        }
        self.stage_texture_generation = 0;
        self.engine_state = EngineState::Stopped;
        self.last_status_message = "引擎已手动停止".to_owned();
        self.show_toast("纯 Rust Flash 引擎已停止".to_owned());
        self.ui_dirty = true;
    }
}
