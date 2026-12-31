//! Complete action routing for `aoqi-client`:
//! - All `aoqi_ui::UiAction` intents
//! - `aoqi_compat::HostAction` callbacks from the Flash movie
//! - `aoqi_ipc::EngineControlCmd` messages from supervisor / CLI
//! - Live `EmbeddedLoginSession` polling & DPAPI encrypted cookie persistence
//! - `AutomationHub` driver for DailyEngine, QueueScheduler, and QuickCommands

use std::path::{Path, PathBuf};
use super::external_page::ExternalPage;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use aoqi_auth::{account_session_path, CookieJarStore, EmbeddedLoginSession, LoginState, EMBEDDED_LOGIN_URL};
use aoqi_automation::{
    analyze_battle_json, build_auto_recovery_xt, DailyStepAction, ReplayStore,
};
use aoqi_cache::AssetCache;
use aoqi_compat::{HostAction, HostValue};
use aoqi_config::sanitize_account_id;
use aoqi_ipc::{EngineControlCmd, EngineEvent};
use aoqi_protocol::{
    decode_formation_code, decode_model_rules_code,
    encode_formation_code, encode_model_rules_code, format_mb, validate_furnace_recipe,
    validate_gift_share_url, AccountProfileSummary, AutomationCommand, BattleMode,
    CommandPriority, CultivationCheckEntry, EngineBackendKind, EngineState, FrameRateTarget,
    GrindAction, PacketDirection, PacketRecordMode, QueueRunState, QueueStage, ResolutionTarget,
    LEGEND_STONE_NAMES, TREASURE_VAULT_MODES,
};
use aoqi_telemetry::{unix_millis, LogLevel};
use aoqi_ui::theme::apply_theme;
use aoqi_ui::{LoginPhase, UiAction};
use serde_json::json;

use super::app::ClientRuntime;

const QUEUE_BATTLE_TIMEOUT: Duration = Duration::from_secs(60);

impl ClientRuntime {
    /// Process all UI actions emitted during the last `draw_aoqi_ui` frame.
    pub fn handle_ui_actions(&mut self, actions: Vec<UiAction>) {
        for action in actions {
            // Discard the rest of an old frame after a profile boundary.
            let boundary = matches!(action, UiAction::SwitchAccount(_) | UiAction::RemoveAccount(_));
            self.handle_single_ui_action(action);
            if boundary { break; }
        }
    }

    fn handle_single_ui_action(&mut self, action: UiAction) {
        if self.feedback.ride.busy() && matches!(action,
            UiAction::StartDaily | UiAction::ResumeDaily | UiAction::RequestRankedMatch(..)
            | UiAction::TriggerSuicideGrind | UiAction::RecoverQueueCheckpoint
            | UiAction::RunStoryTasks(_) | UiAction::ContinueStoryTask { .. }
            | UiAction::ToggleRecordPacket(_) | UiAction::SendCustomXt { .. }
        ) {
            self.show_toast("请先等待灵骑操作完成".into());
            return;
        }
        if (self.feedback.ranked.is_some() || self.feedback.elite.active()) && matches!(action,
            UiAction::StartDaily | UiAction::ResumeDaily | UiAction::StartQueue
            | UiAction::StartSingleQueue(_) | UiAction::ResumeQueue | UiAction::TriggerSuicideGrind
            | UiAction::RunStoryTasks(_) | UiAction::ContinueStoryTask { .. }
            | UiAction::OpenActivityEntry { .. } | UiAction::SubmitQuickCommand { .. }
            | UiAction::ToggleRecordPacket(_) | UiAction::SendCustomXt { .. }
            | UiAction::ApplyPreview { .. } | UiAction::ApplyFormation(_) | UiAction::ApplyBagCode(_)
            | UiAction::WatchNextEvolution(true) | UiAction::HealAtHospital
            | UiAction::ClearBag | UiAction::ChallengeTreasureVault(_) | UiAction::ChargeRide { .. }
        ) {
            self.show_toast(if self.feedback.elite.active() {
                "请先在设置中停止自动精英监听"
            } else {
                "排位进行中，请先停止连续排位"
            }.into());
            return;
        }
        match action {
            UiAction::Browse(kind) => self.pick_file(kind),
            // --- Engine & Performance ---
            UiAction::ApplyPreset(preset) => {
                self.settings.apply_preset(preset);
                let resolved_fps = self.effective_target_fps();
                self.settings.performance.target_fps = resolved_fps;
                let resolved_res = self
                    .hardware
                    .resolve_resolution(self.settings.performance.resolution);
                if let Some(engine) = self.engine.as_mut() {
                    engine.apply_preset(preset);
                    engine.set_target_fps(resolved_fps);
                    engine.set_resolution_target(self.settings.performance.resolution, resolved_res);
                    self.sync_stage_texture();
                }
                self.reconfigure_surface_if_fps_changed();
                self.sync_cache_budget();
                self.show_toast(format!("已切换性能方案：{}", preset.label_zh()));
            }
            UiAction::AutoTuneForHardware => {
                self.settings.apply_hardware_profile(&self.hardware);
                let resolved_res = self.hardware.resolve_resolution(ResolutionTarget::Auto);
                let resolved_fps = self.effective_target_fps();
                if let Some(engine) = self.engine.as_mut() {
                    engine.apply_preset(self.settings.performance.preset);
                    engine.set_quality(self.settings.performance.quality);
                    engine.set_resolution_target(ResolutionTarget::Auto, resolved_res);
                    engine.set_target_fps(resolved_fps);
                    engine.set_auto_adapt(self.settings.performance.auto_adapt);
                    engine.set_frame_interp(self.settings.display.frame_interp);
                    self.sync_stage_texture();
                }
                self.reconfigure_surface_if_fps_changed();
                self.sync_cache_budget();
                self.show_toast(format!(
                    "已按硬件自动优化：{} · {} · {}帧",
                    self.settings.performance.preset.label_zh(),
                    resolved_res.short_label(),
                    resolved_fps
                ));
            }
            UiAction::SetResolutionTarget(target) => {
                self.settings.performance.resolution = target;
                let resolved_res = self.hardware.resolve_resolution(target);
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_resolution_target(target, resolved_res);
                    self.sync_stage_texture();
                }
                let label = if target == ResolutionTarget::Auto {
                    format!("自动 ({})", resolved_res.short_label())
                } else {
                    target.label_zh().to_owned()
                };
                self.show_toast(format!("分辨率已切换：{label}"));
            }
            UiAction::SetFrameRateTarget(target) => {
                self.settings.performance.fps_target = target;
                let resolved_fps = self.effective_target_fps();
                self.settings.performance.target_fps = resolved_fps;
                if resolved_fps >= 90 && self.settings.display.frame_interp == 0 {
                    self.settings.display.frame_interp = 1;
                }
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_target_fps(resolved_fps);
                    engine.set_frame_interp(self.settings.display.frame_interp);
                    self.sync_stage_texture();
                }
                self.reconfigure_surface_if_fps_changed();
                let label = if target == FrameRateTarget::Auto {
                    format!("自动 ({resolved_fps} 帧)")
                } else {
                    target.label_zh().to_owned()
                };
                self.show_toast(format!("帧率上限已切换：{label}"));
            }
            UiAction::SetAutoAdapt(enabled) => {
                self.settings.performance.auto_adapt = enabled;
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_auto_adapt(enabled);
                    self.sync_stage_texture();
                }
                self.show_toast(if enabled {
                    "已开启智能防掉帧自适应".to_owned()
                } else {
                    "已关闭智能自适应（锁定手动分辨率）".to_owned()
                });
            }
            UiAction::SetAutomationEcoThrottle(enabled) => {
                self.settings.performance.automation_eco_throttle = enabled;
                self.show_toast(if enabled {
                    "已开启挂机自动化智能省电降帧".to_owned()
                } else {
                    "已关闭挂机自动化省电降帧".to_owned()
                });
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
                self.settings.performance.fps_target = FrameRateTarget::from_fps_nearest(fps);
                if let Some(engine) = self.engine.as_mut() {
                    engine.set_target_fps(fps);
                }
                self.reconfigure_surface_if_fps_changed();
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
                self.settings.game.full_battle_effects = !enabled;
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
                if let Some(tw) = self.tool_window.as_mut() {
                    let _ = apply_theme(tw.egui_winit.egui_ctx(), theme);
                    tw.dirty = true;
                    tw.urgent_redraw = true;
                }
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
                self.capture_user_screenshot(None, self.settings.display.hide_launcher_windows_on_capture);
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
                self.sync_visual_rules();
                self.settings.normalize();
                self.hub.apply_settings(&self.settings);
                match self.profile.save(&self.paths, &self.settings) {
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
                    .unwrap_or_else(|| EMBEDDED_LOGIN_URL.to_owned());
                self.start_web_login(target);
            }
            UiAction::CancelWebLogin => {
                self.cancel_web_login();
            }
            UiAction::RespondToExternalPage { id, accept } => {
                if let Err(err) = ExternalPage::respond(&mut self.external_page, id, accept, |url| {
                    aoqi_win32::shell_open(Path::new(url))
                }) {
                    self.show_toast(format!("无法打开默认浏览器：{err}"));
                }
                self.ui_dirty = true;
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

            // --- Resources, Cultivation & Exchange Center (资源) ---
            UiAction::PreviewBattleCard => {
                self.show_battle_card("战前预览".into(), true);
            }
            UiAction::ScanVisualAssets => {
                self.ui_app.state.local_assets = Some(self.cache.visual_catalog());
                self.mark_tool_window_dirty();
            }
            UiAction::RefreshResources => {
                self.submit_action("材料", "MaterialExtension", "3_11", json!({}));
                self.submit_action("背包", "PJXExtension", "2_1_10", json!({}));
            }
            UiAction::ExportResourceLogsCsv => {
                let csv = self.hub.export_material_changes_csv();
                let dir = self.paths.logs_dir.join(&self.settings.active_account_id).join("material-changes");
                let _ = std::fs::create_dir_all(&dir);
                let out = dir.join(format!("material_changes_{}.csv", unix_millis()));
                match std::fs::write(&out, csv) {
                    Ok(()) => self.show_toast(format!(
                        "资源变动日志已导出：{}",
                        out.display()
                    )),
                    Err(err) => self.show_toast(format!("导出 CSV 失败：{err}")),
                }
            }
            UiAction::ClearResourceLogs => {
                self.hub.clear_material_changes();
                self.ui_snapshots_dirty = true;
                self.show_toast("已清除当前会话资源变动日志".to_owned());
            }
            UiAction::StartCultivationCheck(target) => {
                let entries = self.hub.live_formation().map(|spec| {
                    spec.slots.iter().map(|slot| CultivationCheckEntry::compare(slot, target))
                        .collect::<Vec<_>>()
                }).unwrap_or_default();
                let count = entries.len();
                let known = entries.iter().filter(|item| item.power > 0).count();
                self.hub.set_cultivation_results(entries);
                self.ui_snapshots_dirty = true;
                if count == 0 {
                    self.show_toast("尚未读取阵容，请先在游戏里打开布阵界面".into());
                } else {
                    self.show_toast(format!("已读取 {count} 只精灵，其中 {known} 只有独立战力数据"));
                }
            }
            UiAction::RefreshShop(shop) => {
                let (ext, cmd, _) = shop.xt_extension_and_query();
                self.hub.invalidate_shop(shop);
                self.ui_snapshots_dirty = true;
                self.submit_action(shop.label_zh(), ext, cmd, json!({}));
            }
            UiAction::ExchangeShopItem {shop, item_id, item_name, count} => {
                let Some(item) = aoqi_protocol::SHOP_CATALOG_ITEMS.iter()
                    .find(|i| i.shop == shop && i.id == item_id && i.name == item_name && count > 0 && count <= i.limit) else {
                    self.show_toast("商品或数量无效，请重新选择".into());
                    return;
                };
                let verified = || self.hub.world_snapshot().shop_offers.iter()
                    .any(|offer| offer.matches(item,count,unix_millis()));
                if !verified() {
                    self.show_toast("商品、币种、价格或余量未经近期回包确认，请刷新商店".into());
                    return;
                }
                let (ext, _, cmd) = shop.xt_extension_and_query();
                let price = u64::from(item.price) * u64::from(count);
                if self.confirm_cost(&format!("兑换 {item_name} ×{count}，按最近报价消耗 {price} {}。是否继续？",shop.currency_label_zh())) {
                    if !self.hub.take_shop_offer(item, count, unix_millis()) {
                        self.show_toast("报价已失效，请重新刷新商店".into());
                        return;
                    }
                    self.submit_action(&format!("兑换 {item_name} ×{count}"),ext,cmd,json!({"id":item_id,"count":count}));
                }
            }

            UiAction::SaveDailyPreset => {
                let old = std::mem::replace(
                    &mut self.settings.daily_preset.saved_preset_items,
                    self.settings.daily_preset.items.clone(),
                );
                match self.profile.save(&self.paths, &self.settings) {
                    Ok(_) => self.show_toast("当前选择已保存为日常预选。".into()),
                    Err(err) => {
                        self.settings.daily_preset.saved_preset_items = old;
                        self.show_toast(format!("保存日常预选失败：{err}"));
                    }
                }
            }
            UiAction::ApplySavedDailyPreset => {
                self.settings.daily_preset.items = self.settings.daily_preset.saved_preset_items.clone();
                self.show_toast(format!(
                    "已载入默认预选（共 {} 项）",
                    self.settings.daily_preset.items.len()
                ));
            }
            UiAction::OpenTreasureVault(mode_idx) => {
                let Some(mode_name) = TREASURE_VAULT_MODES.get(mode_idx as usize) else {
                    self.show_toast("宝库模式无效，请重新选择。".into());
                    return;
                };
                self.submit_action(&format!("打开宝库（{mode_name}）"),
                    "TimelinessActExtension", "trove_open", json!({ "mode": mode_idx }));
            }
            UiAction::ChallengeTreasureVault(mode_idx) => {
                let Some(mode_name) = TREASURE_VAULT_MODES.get(mode_idx as usize) else {
                    self.show_toast("宝库模式无效，请重新选择。".into());
                    return;
                };
                self.submit_action(&format!("挑战宝库（{mode_name}）"),
                    "ChallengeExtensionV2", "trove_challenge", json!({ "mode": mode_idx }));
            }
            UiAction::RunLegendFurnace {
                sources,
                target,
                repeat,
            } => match validate_furnace_recipe(sources, target) {
                Err(msg) => self.show_toast(msg.to_owned()),
                Ok(()) => {
                    let tgt_name = LEGEND_STONE_NAMES
                        .get(target as usize)
                        .copied()
                        .unwrap_or("传说石");
                    if !(1..=99).contains(&repeat) {
                        self.show_toast("炼化次数应为 1 到 99 次。".into());
                        return;
                    }
                    self.submit_action(&format!("炼化「{tgt_name}」×{repeat}"),
                        "FurnaceExtension", "furnace_refine", json!({
                            "sources": sources, "target": target, "repeat": repeat,
                        }));
                }
            },

            // --- Daily & Queue & Commands ---
            UiAction::StartDaily => {
                if let Err(msg) = self.hub.start_live_daily(self.settings.daily_preset.clone()) {
                    self.show_toast(msg.to_owned());
                    return;
                }
                self.daily_wait_until = None;
                self.daily_event_deadline = None;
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
            UiAction::StartQueue | UiAction::StartSingleQueue(_) | UiAction::ResumeQueue
            | UiAction::TriggerSuicideGrind if {
                let status = self.hub.status_snapshot();
                status.daily.active || status.story.active || self.ui_app.state.record_mode != PacketRecordMode::Idle
            } => {
                self.show_toast("请先停止录制、日常或剧情任务，再启动刷关".to_owned());
            }
            UiAction::StartQueue | UiAction::StartSingleQueue(_) => {
                let cfg = if let UiAction::StartSingleQueue(idx) = action {
                    let Some(single) = self.settings.queue.single_stage(idx) else {
                        self.show_toast("所选关卡已被移除，请重新选择".to_owned());
                        return;
                    };
                    single
                } else {
                    self.settings.queue.clone()
                };
                if !self.engine.as_ref().is_some_and(|e| e.has_active_socket())
                    || !self.hub.world_snapshot().player.logged_in {
                    self.show_toast("请先登录并进入游戏，再开始刷关".to_owned());
                    return;
                }
                if self.queue_in_flight.is_some() || self.hub.queue_snapshot().state == QueueRunState::Running {
                    self.show_toast("队列运行中，请先停止当前任务".to_owned());
                    return;
                }
                if !cfg.stages.iter().any(|stage| stage.enabled) {
                    self.show_toast("请先添加并启用一个阶段".to_owned());
                    return;
                }
                if cfg.auto_ride_charge && cfg.ride_id == 0 {
                    self.show_toast("请先在刷关队列刷新并选择要检查的灵骑".into());
                    return;
                }
                if let Some(stage) = cfg.stages.iter().find(|s| s.enabled && s.recorded_summary().is_none()
                    && (s.target_code.trim().is_empty() || s.target_code == "ArenaExtension/16_24_A")) {
                    self.show_toast(format!("「{}」没有可用的挑战目标，请先录制", stage.name));
                    return;
                }
                self.queue_in_flight = None;
                self.queue_next_step_at = None;
                self.queue_notified_terminal = false;
                if !self.arm_ride(&cfg) {
                    return;
                }
                let show_card = self.settings.game.show_queue_card && !cfg.headless;
                self.hub.start_queue(cfg);
                if show_card {
                    let name = self.hub.queue_snapshot().current_stage_name.unwrap_or_else(|| "刷关队列".into());
                    if let Some(deadline) = self.show_battle_card(name, false) {
                        self.queue_next_step_at = Some(deadline);
                    }
                }
                self.feedback.queue_checks_due = true;
                self.sync_queue_headless();
                self.show_toast(self.hub.queue_snapshot().last_message);
            }
            UiAction::PauseQueue => {
                self.hub.pause_queue();
                self.sync_queue_headless();
                self.show_toast(self.hub.queue_snapshot().last_message);
            }
            UiAction::ResumeQueue => {
                if !self.engine.as_ref().is_some_and(|e| e.has_active_socket()) {
                    self.show_toast("请重新连接后再继续".to_owned());
                    return;
                }
                self.queue_notified_terminal = false;
                self.hub.resume_queue();
                if self.queue_in_flight.is_none() {
                    self.feedback.queue_checks_due = true;
                }
                self.sync_queue_headless();
                self.show_toast(self.hub.queue_snapshot().last_message);
            }
            UiAction::CancelQueue => {
                self.queue_in_flight = None;
                self.queue_next_step_at = None;
                self.feedback.ride.disarm();
                self.hub.cancel_queue();
                self.sync_queue_headless();
                self.show_toast("刷关队列已停止".to_owned());
            }
            UiAction::ResetQueueProgress => {
                self.queue_in_flight = None;
                self.queue_next_step_at = None;
                self.queue_notified_terminal = false;
                self.feedback.ride.disarm();
                self.hub.reset_queue_progress();
                self.sync_queue_headless();
                self.show_toast("刷关进度已重置回第 1 阶段".to_owned());
            }
            UiAction::ToggleRecordPacket(mode) => {
                if mode != PacketRecordMode::Idle && (self.settings.queue.stages.is_empty()
                    || self.queue_in_flight.is_some()
                    || self.hub.queue_snapshot().state == QueueRunState::Running
                    || !self.engine.as_ref().is_some_and(|e| e.has_active_socket())) {
                    self.ui_app.state.record_mode = PacketRecordMode::Idle;
                    if let Some(engine) = self.engine.as_ref() {
                        engine.set_record_outbound_xt(false);
                    }
                    self.show_toast("录制前请先进入游戏、停止队列，并确认已添加关卡".to_owned());
                    return;
                }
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
            UiAction::SendStageReset(idx) => {
                if let Some(stage) = self.settings.queue.stages.get(idx).cloned() {
                    if let (Some(ext), Some(cmd)) = (stage.reset_ext, stage.reset_cmd) {
                        if aoqi_automation::QueueDirective::requires_manual_action(&ext, &cmd) {
                            self.show_toast("该操作不能用作重置，请重新录制".into());
                            return;
                        }
                        let params = stage.reset_params.unwrap_or_else(|| json!({}));
                        self.submit_action("重置当前关卡", &ext, &cmd, params);
                    } else {
                        self.show_toast("当前阶段尚未录制重置命令，请先点击「录制重置」".to_owned());
                    }
                } else {
                    self.show_toast("请先添加或选中一个刷关阶段".to_owned());
                }
            }
            UiAction::HealAtHospital => {
                let (ext, cmd, params) = build_auto_recovery_xt();
                self.submit_action("精灵医院回血", &ext, &cmd, params);
            }
            UiAction::ResetSpecialStage(grp) => {
                self.submit_action(&format!("重置第 {grp} 组小关"), "ChallengeExtensionV2",
                    "reset_special_group", json!({ "group": grp }));
            }
            UiAction::ReturnLastChallenge => {
                self.submit_action("回到上次挑战", "ChallengeExtensionV2", "return_last_challenge", json!({}));
            }
            UiAction::OpenMiracleShuraChallenge => {
                self.submit_action("奇迹修尔挑战", "ChallengeExtensionV2", "1024_1", json!({ "open": true }));
            }
            UiAction::TriggerSuicideGrind => {
                let pet = self.settings.queue.suicide_pet_id;
                if self.queue_in_flight.is_some() || self.hub.queue_snapshot().state == QueueRunState::Running {
                    self.show_toast("请先停止正在执行的队列".to_owned());
                } else if !self.engine.as_ref().is_some_and(|e| e.has_active_socket()) {
                    self.show_toast("请先登录并进入游戏".to_owned());
                } else if self.settings.game.auto_recovery || self.settings.queue.hospital_heal {
                    self.show_toast("请先关闭战斗设置的「自动回血」与队列的「医院回血」".to_owned());
                } else if pet != 0 && !self.hub.live_formation().is_some_and(|f|
                    f.slots.len() == 1 && f.slots[0].pet_id == pet) {
                    self.show_toast(format!("请手动仅上阵精灵 {pet}，并重新获取阵型后再试"));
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
                    self.queue_next_step_at = Some(Instant::now() +
                        Duration::from_millis(suicide_cfg.suicide_interval_ms.clamp(200, 10_000)));
                    self.queue_notified_terminal = false;
                    self.feedback.ride.disarm();
                    self.hub.start_queue(suicide_cfg);
                    self.feedback.queue_checks_due = true;
                    self.show_toast("单次挑战已排队，开始前可停止队列".to_owned());
                }
            }
            UiAction::RecoverQueueCheckpoint if self.queue_in_flight.is_some()
                || self.hub.queue_snapshot().state == QueueRunState::Running => {
                self.show_toast("请先停止当前任务，再尝试读取断点".to_owned());
            }
            UiAction::RecoverQueueCheckpoint => match self.hub.recover_queue_checkpoint(None) {
                Ok(true) => {
                    self.feedback.ride.disarm();
                    self.hub.pause_queue();
                    self.queue_in_flight = None;
                    self.queue_next_step_at = None;
                    self.queue_notified_terminal = false;
                    self.sync_queue_headless();
                    self.show_toast("已读取刷关断点，请核对进度后点击继续运行".to_owned());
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
            UiAction::ExportReplaySummary(idx) => {
                if let Some(summary) = self.saved_replays.get(idx) {
                    let out = self
                        .paths
                        .replays_dir
                        .join(format!("analysis_{}.json", summary.battle_id));
                    match serde_json::to_string_pretty(summary)
                        .ok()
                        .and_then(|s| std::fs::write(&out, s).ok())
                    {
                        Some(()) => self.show_toast(format!(
                            "已导出战报解析：replays/analysis_{}.json",
                            summary.battle_id
                        )),
                        None => self.show_toast("导出战报解析失败".to_owned()),
                    }
                } else {
                    self.show_toast("未选中可导出的战报".to_owned());
                }
            }
            UiAction::ClearSavedReplays => match self.hub.clear_saved_replays() {
                Ok(n) => {
                    self.saved_replays.clear();
                    self.ui_app.state.selected_replay_index = 0;
                    self.show_toast(format!("已清空 {n} 份历史回放"));
                }
                Err(err) => self.show_toast(format!("回放清理失败：{err}")),
            },

            // --- Activity (活动) ---
            UiAction::OpenActivityEntry { id, name, ext, cmd } => {
                let matches = |entry: &aoqi_protocol::ActivityCatalogEntry| {
                    entry.id == id && entry.name == name && entry.ext == ext && entry.cmd == cmd
                };
                let challenge = aoqi_protocol::SPIRIT_ACTIVITY_CATALOG.iter().any(matches);
                if !challenge && !aoqi_protocol::WEEKLY_ACTIVITY_CATALOG.iter().any(matches) {
                    self.show_toast("活动目录不匹配，未提交".into());
                    return;
                }
                let status = self.hub.status_snapshot();
                if status.daily.active || status.story.active
                    || matches!(status.queue.state, QueueRunState::Running | QueueRunState::Paused)
                {
                    self.show_toast("日常、剧情或队列尚未结束，请稍后再提交活动请求".into());
                    return;
                }
                if challenge && !self.confirm_cost(&format!("提交一次「{name}」请求？该活动可能开始挑战并消耗次数。")) {
                    return;
                }
                let params = match id.as_str() {
                    // Match the existing daily activity and arena query shapes.
                    "timeliness_daily" | "arena_weekly" => json!({}),
                    _ => json!({ "activity_id": id }),
                };
                self.submit_action(&name, &ext, &cmd, params);
            }
            UiAction::EnqueueActivityStage { id, name, ext, cmd } => {
                if !aoqi_protocol::SPIRIT_ACTIVITY_CATALOG.iter().any(|entry|
                    entry.id == id && entry.name == name && entry.ext == ext && entry.cmd == cmd)
                {
                    self.show_toast("活动目录不匹配，未加入队列".into());
                    return;
                }
                let params=json!({"activity_id":id});
                if self.settings.queue.stages.iter().any(|stage| stage.recorded_ext.as_ref()==Some(&ext)
                    && stage.recorded_cmd.as_ref()==Some(&cmd) && stage.recorded_params.as_ref()==Some(&params)) {
                    self.show_toast("该活动已在队列中".into());
                    return;
                }
                let mut stage=QueueStage::new(name.clone(),GrindAction::Run,format!("{ext}/{cmd}"));
                stage.recorded_ext=Some(ext);
                stage.recorded_cmd=Some(cmd);
                stage.recorded_params=Some(params);
                stage.enabled=false;
                self.settings.queue.stages.push(stage);
                self.show_toast(format!("已加入「{name}」，请在刷关队列核对后启用"));
            }
            UiAction::RunGoldenEgg => self.submit_action("免费砸金蛋","TimelinessActExtension","golden_egg_free",json!({"free_only":true})),
            UiAction::ClaimGuestGiftBag(url) => match validate_gift_share_url(&url) {
                Err(msg) => self.show_toast(msg.to_owned()),
                Ok(url) => self.submit_action("访客福袋","TimelinessActExtension","guest_gift_claim",json!({"share_url":url})),
            },
            UiAction::RequestRankedMatch(limit, goal) => self.begin_ranked(limit, goal),
            UiAction::StopRanked => self.end_ranked("停止自动操作，进行中的匹配请在游戏内接管"),
            UiAction::RequestStarHunt => {
                if let Err(reason) = self.run_single_hunt(false) {
                    self.ui_app.state.hunt_status = reason.to_string();
                    self.show_toast(reason.to_string());
                }
            }
            UiAction::ToggleRedPacketListen(start) => {
                let enabled = start && self.engine.as_ref().is_some_and(|e| e.has_active_socket());
                self.ui_app.state.red_packet_listening = enabled;
                self.show_toast(match (start, enabled) {
                    (true, false) => "进入服务器后才能开启提醒",
                    (_, true) => "已开启聊天关键词提醒，不会自动领取",
                    _ => "已关闭聊天提醒",
                }.into());
            }

            // --- Lineup, Formation Codes & Bag Codes (阵容) ---
            UiAction::ApplyPreview { .. } | UiAction::ApplyFormation(_)
            | UiAction::ApplyBagCode(_) | UiAction::ClearBag
                if self.hub.queue_snapshot().state == QueueRunState::Running
                    || self.queue_in_flight.is_some() || self.lineup_write_pending()
                    || self.feedback.waiting("PJXExtension", "2_2_10")
                    || self.ui_app.state.record_mode != PacketRecordMode::Idle => {
                self.show_toast("请先暂停刷关、停止录制并等待当前操作结算".into());
            }
            UiAction::ParseFormationCode(raw) => match decode_formation_code(&raw) {
                Ok(spec) => {
                    let count = spec.slots.len();
                    let name = spec.name.clone();
                    self.ui_app.state.parsed_formation_preview = Some(spec);
                    self.show_toast(format!("已解析阵型「{name}」（{count} 只精灵）"));
                }
                Err(msg) => self.show_toast(msg),
            },
            UiAction::CopyFormationCode(spec) => {
                let code = encode_formation_code(&spec);
                self.copy_text_to_clipboard(code);
                self.show_toast("阵型码已为您复制到剪切板咯，快去分享吧~".to_owned());
            }
            UiAction::ApplyPreview { spec, chain } => {
                if let Err(error) = aoqi_protocol::validate_lineup(&spec.slots) {
                    self.show_toast(error);
                    return;
                }
                let (ext, cmd, mut params) = aoqi_automation::build_formation_apply_xt(&spec);
                if chain {
                    params["chain_mode"] = json!(true);
                }
                let label = if chain { "连战布阵" } else { "布阵" };
                self.hub.discard_lineup();
                self.submit_action(&format!("{label}「{}」", spec.name), &ext, &cmd, params);
            }
            UiAction::SaveBagCode(name) => {
                let name = name.trim();
                if name.is_empty() || name.contains('|') || name.chars().any(char::is_control) {
                    self.show_toast("请填写背包名称，不能包含分隔符 | 或换行".into());
                    return;
                }
                self.request_bag(super::bag::BagRequest::Save(name.to_owned()));
            }
            UiAction::ApplyBagCode(name) => {
                let Some(bp) = self.settings.game.bag_presets.iter().find(|b| b.name == name).cloned() else {
                    self.show_toast("未找到背包码".into());
                    return;
                };
                if aoqi_protocol::BagCodePreset::from_pets(&bp.name, bp.pet_ids.clone(), bp.updated_at_ms)
                    .as_ref() != Some(&bp) {
                    self.show_toast("背包码和精灵编号不一致，请重新保存".into());
                } else {
                    self.request_bag(super::bag::BagRequest::Prepare(bp.pet_ids));
                }
            }
            UiAction::ClearBag => self.request_bag(super::bag::BagRequest::Prepare(Vec::new())),
            UiAction::RemoveBagCode(name) => {
                if !self.confirm_local(&format!("确认删除本地背包码「{name}」？")) {
                    return;
                }
                let mut next = self.settings.clone();
                next.game.bag_presets.retain(|b| b.name != name);
                match self.profile.save(&self.paths, &next) {
                    Ok(()) => {
                        self.settings.game.bag_presets = next.game.bag_presets;
                        self.show_toast(format!("已移除本地背包码「{name}」"));
                    }
                    Err(e) => self.show_toast(format!("删除失败，已保留原背包码：{e}")),
                }
            }

            // --- Story Tasks (剧情) ---
            UiAction::RefreshStoryTasks => {
                self.submit_action("同步剧情任务", "TaskExtension", "6_0", json!({}));
            }
            UiAction::RunStoryTasks(ids) => match self.hub.start_story(ids) {
                Ok(count) => self.show_toast(format!("已排队 {count} 项剧情，每项等待服务器确认。")),
                Err(msg) => self.show_toast(msg.to_owned()),
            },
            UiAction::AdvanceStoryTaskStep(tid) => {
                self.handle_single_ui_action(UiAction::RunStoryTasks(vec![tid]));
            }
            UiAction::ContinueStoryTask { task_id, step } => match self.hub.continue_story(task_id, step) {
                Ok(_) => self.show_toast(format!("剧情 #{task_id} 已从步骤 {step} 继续，等待确认。")),
                Err(msg) => self.show_toast(msg.to_owned()),
            },
            UiAction::CancelStoryTasks => {
                self.hub.stop_story("已停止后续剧情。已发送的步骤请刷新核对。".into());
                self.ui_dirty = true;
            }

            // --- Other: Ride, Beast, Clothes, Alliance Power, Lucky DID (其它) ---
            UiAction::RefreshRides => self.refresh_rides(),
            UiAction::ChargeRide { ride_id, count } => self.manual_charge(ride_id, count),
            UiAction::RefreshBeasts => self.submit_action("刷新源兽","SourceBeastExtension","beast_list",json!({})),
            UiAction::ConvertBeast { mode } => {
                let cmd=match mode {1=>"beast_hunt_5",2=>"beast_hunt_50",0=>"beast_convert",_=>return};
                if self.confirm_cost("确认执行所选源兽操作？此操作可能消耗游戏资源。") {
                    self.submit_action("源兽操作","SourceBeastExtension",cmd,json!({"mode":mode}));
                }
            }
            UiAction::PurchaseClothes {item_id,name,diamond_cost} => {
                self.submit_action(&format!("购买 {name}"),"ClothesExtension","buy_clothes",json!({"id":item_id,"cost":diamond_cost}));
            }
            UiAction::RefreshAlliancePower => self.submit_action("联盟成员","LeagueExtension","league_members",json!({})),
            UiAction::QueryLuckyDid(did) => {
                let did = did.trim();
                if did.is_empty() || !did.bytes().all(|c| c.is_ascii_digit()) {
                    self.show_toast("请输入数字多多号".into());
                } else {
                    self.submit_action("查询多多号","UserExtension","query_player_info",json!({"did":did}));
                }
            }
            UiAction::ReadLiveFormation => {
                self.request_lineup(super::lineup::LineupRequest::Preview(self.ui_app.state.formation_code_input.clone()));
            }
            UiAction::RecordBeforeEvolution => self.request_lineup(super::lineup::LineupRequest::Before),
            UiAction::CompareAfterEvolution => self.request_lineup(super::lineup::LineupRequest::After),
            UiAction::ClearEvolutionRecord => self.clear_evolution_record(),
            UiAction::WatchNextEvolution(start) => self.toggle_elite_watch(start),
            UiAction::ApplyFormation(name) => {
                if let Some((ext,cmd,params))=self.hub.resolve_formation_apply_xt(&name) {
                    if !self.confirm_cost(&format!("确认将「{name}」应用到游戏内？提交后请核对实际站位。")) {
                        return;
                    }
                    self.hub.discard_lineup();
                    self.submit_action(&format!("布阵「{name}」"),&ext,&cmd,params);
                } else {self.show_toast(format!("未找到阵型「{name}」"));}
            }
            UiAction::ImportModelRulesCode {
                code,
                for_bag,
                overwrite,
            } => {
                let cleaned = code.trim().trim_start_matches("MYMODEL").trim();
                match decode_model_rules_code(cleaned) {
                    Ok(rules) if !rules.is_empty() => {
                        let count = rules.len();
                        let dst = if for_bag {
                            &mut self.settings.game.bag_transmog_rules
                        } else {
                            &mut self.settings.game.model_rules
                        };
                        if overwrite {
                            dst.clear();
                        }
                        for r in rules {
                            if let Some(ex) = dst.iter_mut().find(|x| x.source_id == r.source_id) {
                                ex.target_id = r.target_id;
                            } else {
                                dst.push(r);
                            }
                        }
                        self.ui_app.state.model_code_input.clear();
                        self.show_toast(format!(
                            "改模码已导入 {count} 条（{}）",
                            if overwrite { "全覆盖" } else { "合并" }
                        ));
                    }
                    Ok(_) => self.show_toast("改模码中没有规则".to_owned()),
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
                    self.copy_text_to_clipboard(code.clone());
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
                            self.show_toast(format!("阵型已导出至 {}", out.display()));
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
            UiAction::OpenCacheFolder => {
                let cache_dir = self.paths.account_cache_dir(&self.settings.active_account_id);
                let _ = aoqi_win32::shell_open(&cache_dir);
            }
            UiAction::ToggleSidebar => {
                // `aoqi-ui` already toggled `settings.display.sidebar_collapsed`.
                // `on_about_to_wait` reconciles the detached Automation Control Window visibility.
                self.tool_window_focus_requested = !self.settings.display.sidebar_collapsed;
                self.mark_tool_window_dirty();
                self.ui_dirty = true;
            }
            UiAction::ToggleCompactMode => {
                // `aoqi-ui` already toggled `ui_app.state.compact_mode`.
                self.mark_tool_window_dirty();
                self.ui_dirty = true;
            }
            UiAction::ToggleDevMode => {
                self.mark_tool_window_dirty();
                self.ui_dirty = true;
            }
        }
    }

    /// Handle UI-facing host actions queued by `AoqiHostBridge` during `tick_and_render`.
    pub fn handle_host_actions(&mut self, actions: Vec<HostAction>) {
        for action in actions {
            match action {
                HostAction::OpenWebLogin { url, kind } => {
                    if self.login_session.is_some() {
                        continue;
                    }
                    let target = if url.trim().is_empty() {
                        EMBEDDED_LOGIN_URL.to_owned()
                    } else {
                        url
                    };
                    self.logger.log_src(
                        LogLevel::Info,
                        "auth",
                        format!("SWF 触发官方登录请求 ({kind})"),
                    );
                    self.start_web_login(target.clone());
                    if self.login_backdrop.is_none() {
                        self.login_backdrop = self.load_login_backdrop();
                        self.ui_app.state.login_backdrop = self.login_backdrop.as_ref().map(|t| t.id());
                    }
                    self.ui_dirty = true;
                    self.broadcast_ipc(EngineEvent::WebLoginRequested { url: target, kind });
                }
                HostAction::OpenExternalOverlay { url, kind } => {
                    self.external_page = ExternalPage::parse(&url, &kind);
                    if self.external_page.is_none() {
                        self.show_toast("已拦截未知来源或格式错误的网页请求".to_owned());
                    }
                    self.ui_dirty = true;
                }
                HostAction::CloseOverlay => {
                    if self.external_page.take().is_none() && self.login_session.is_none() {
                        self.reset_web_login();
                    }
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
                    // IPC clients request the game texture, never the account toolbar.
                    self.capture_user_screenshot(explicit, true);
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

    /// Poll an active [`EmbeddedLoginSession`], persisting encrypted DPAPI cookies
    /// and injecting them into the engine as soon as login succeeds.
    pub fn poll_web_login(&mut self) {
        let Some(session) = &self.login_session else { return };
        let scale = self.egui_winit.egui_ctx().pixels_per_point();
        let bounds = self.last_stage_rect.map(|stage| {
            let (_, r) = aoqi_ui::stage::login_panel(stage, self.ui_app.state.login_full_page);
            [r.left(), r.top(), r.right(), r.bottom()].map(|v| (v * scale).round() as i32)
        });
        let state = session.poll(bounds, self.ui_app.state.login_full_page);

        match state {
            LoginState::Idle => {}
            LoginState::Launching => {
                self.login_status_text = "正在加载百田登录页…".to_owned();
            }
            LoginState::WaitingUserLogin { .. } => {
                self.login_status_text = "请在游戏内完成百田登录".to_owned();
            }
            LoginState::Succeeded { cookie_count } => {
                self.login_backdrop = None;
                self.ui_app.state.login_backdrop = None;
                let captured = self
                    .login_session
                    .as_ref()
                    .and_then(EmbeddedLoginSession::take_captured_cookies)
                    .unwrap_or_default();
                self.login_session = None;
                self.pending_login_url = None;
                self.login_phase = LoginPhase::Idle;

                self.cookie_jar.merge_cookies(captured.clone());
                let session_path =
                    account_session_path(&self.paths, &self.settings.active_account_id);
                let save_result = self.cookie_jar.save_encrypted(&session_path);
                self.update_active_account_session_badge();

                if let Some(engine) = self.engine.as_mut() {
                    engine.inject_cookies(&captured, true);
                    self.stage_texture_generation = 0;
                    self.sync_stage_texture();
                } else {
                    self.bridge.sync_cookies(&captured);
                }

                self.login_status_text = match save_result {
                    Ok(_) => {
                        self.logger.log_src(LogLevel::Info, "auth", format!("已加密保存 {cookie_count} 条会话"));
                        "官方登录完成，已保存登录状态".to_owned()
                    }
                    Err(err) => {
                        self.logger.log_src(LogLevel::Error, "auth", format!("保存加密会话失败: {err}"));
                        "登录完成，保存失败，下次可能需要重新登录".to_owned()
                    }
                };
                self.show_toast(self.login_status_text.clone());
                self.ui_dirty = true;
            }
            LoginState::Cancelled => {
                self.login_session = None;
                self.login_phase = LoginPhase::Cancelled;
                self.login_status_text = "官方登录已取消".to_owned();
                self.show_toast("官方登录已取消".to_owned());
                self.ui_dirty = true;
            }
            LoginState::Failed(err) => {
                self.login_session = None;
                self.login_phase = LoginPhase::Failed;
                self.login_status_text = if err == aoqi_auth::AuthError::Timeout.to_string() {
                    "登录等待超时".into()
                } else {
                    format!("登录失败：{err}")
                };
                self.logger
                    .log_src(LogLevel::Warn, "auth", format!("官方登录失败: {err}"));
                self.show_toast(self.login_status_text.clone());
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
            self.observe_feedback(&pkt);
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
                        "{:?} {}/{}",
                        pkt.direction,
                        pkt.ext,
                        pkt.cmd
                    ),
                );
            }
            // Live packet recorder ("录制常规 / 录制重置"): captures real outbound gameplay Xt!
            if pkt.direction == PacketDirection::Outbound
                && self.ui_app.state.record_mode != PacketRecordMode::Idle
                && !pkt.ext.is_empty()
                && !pkt.cmd.is_empty()
                && !aoqi_automation::QueueDirective::requires_manual_action(&pkt.ext, &pkt.cmd)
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

            if pkt.direction == PacketDirection::Inbound && pkt.cmd == "1019_1_0" {
                saw_battle = true;
                let payload = pkt.params.as_array().and_then(|arr| arr.iter().find(|p| p.is_object()))
                    .unwrap_or(&pkt.params);
                if let Ok(raw_json) = serde_json::to_string(payload) {
                    if let Ok(summary) = analyze_battle_json(&raw_json) {
                        // Auto-persist every live battle replay so Battle Inspector has full history.
                        let _ = self.hub.save_replay(summary.battle_id, &raw_json);
                        let was_queued = self.queue_in_flight.is_some();
                        if let Some((dir, _)) = self.queue_in_flight.take() {
                            self.hub.settle_queue_battle(&summary);
                            self.feedback.queue_checks_due = true;
                            self.queue_next_step_at =
                                Some(Instant::now() + Duration::from_millis(dir.cooldown_ms));
                        }
                        if (self.settings.game.auto_recovery || (was_queued && self.settings.queue.hospital_heal))
                            && self.hub.queue_snapshot().state != QueueRunState::Failed
                            && self.feedback.ranked.is_none()
                            && !self.feedback.waiting("PJXExtension", "2_1_18")
                        {
                            let (ext, cmd, params) = build_auto_recovery_xt();
                            self.submit_action("战后免费回血", &ext, &cmd, params);
                            if was_queued && !self.feedback.waiting(&ext, &cmd) {
                                self.hub.suspend_queue("战后回血请求失败，请核对当前状态");
                            }
                        }
                        self.broadcast_ipc(EngineEvent::BattleCaptured {
                            summary,
                            raw_json,
                        });
                    } else if self.queue_in_flight.take().is_some() {
                        self.hub.suspend_queue("无法解析战报，请核对结算");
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

        self.expire_feedback(now, has_socket);

        // 1. Drive quick priority commands (`hub.pop_next()`).
        while let Some(cmd) = self.hub.pop_next() {
            let (ok, summary) = self.execute_quick_command(&cmd);
            self.hub.record_result(cmd.label, ok, summary);
            self.ui_dirty = true;
        }

        // One step at a time. A missing 6_4 triggers one read-only list check.
        if let Some(tid) = self.hub.next_story_step(now) {
            let sent = self.engine.as_ref()
                .ok_or_else(|| anyhow::anyhow!("引擎未运行"))
                .and_then(|e| e.send_xt("TaskExtension", "6_2", &json!({ "task_id": tid })));
            if let Err(err) = sent {
                self.hub.stop_story(format!("剧情 #{tid} 发送失败，已停止。{err}"));
            }
            self.ui_dirty = true;
        }

        if self.hub.request_story_readback(now) {
            let sent = self.engine.as_ref().filter(|e| e.has_active_socket())
                .ok_or_else(|| anyhow::anyhow!("服务器未连接"))
                .and_then(|e| e.send_xt("TaskExtension", "6_0", &json!({})));
            if let Err(err) = sent {
                self.hub.stop_story(format!("任务复核失败，请在游戏内核对。{err}"));
            }
            self.ui_dirty = true;
        }

        // 2. Drive DailyEngine state machine.
        if self.feedback.ranked.is_none() && self.hub.auto_daily_on_login(&self.settings.daily_preset) {
            self.daily_wait_until = None;
            self.daily_event_deadline = None;
            self.show_toast("进服自动项目已启动，仅执行已勾选的联盟签到。".into());
        }
        if let Some(deadline) = self.daily_wait_until {
            if now >= deadline {
                self.daily_wait_until = None;
                self.hub.on_daily_action_result(true, "步骤延时完成");
            }
        }
        if let Some(deadline) = self.daily_event_deadline {
            if now >= deadline {
                self.daily_event_deadline = None;
                self.hub.fail_live_daily("等待确认超时，已停止后续日常。请在游戏内核对，未重试。");
                self.ui_dirty = true;
            }
        }

        if let Some((_item, action)) = self.hub.next_daily_action() {
            self.daily_wait_until = None;
            self.daily_event_deadline = None;
            match action {
                DailyStepAction::SendXt { ext, cmd, params } => {
                    if let Some(timeout_ms) = self.hub.arm_daily_reply() {
                        self.daily_event_deadline = Some(now + Duration::from_millis(timeout_ms));
                        let sent = self.engine.as_ref().filter(|e| e.has_active_socket())
                            .ok_or_else(|| anyhow::anyhow!("服务器未连接"))
                            .and_then(|e| e.send_xt(&ext, &cmd, &params));
                        if let Err(err) = sent {
                            self.daily_event_deadline = None;
                            self.hub.fail_live_daily(format!("发送失败，已停止后续日常。{err}"));
                        }
                    } else {
                        self.hub.fail_live_daily("缺少确认步骤，未发送。");
                    }
                }
                DailyStepAction::InvokeBridge { command, .. } if command == "hunt_once" => {
                    if let Err(reason) = self.run_single_hunt(true) {
                        self.daily_event_deadline = None;
                        self.hub.fail_live_daily(format!("猎星已停止。{reason}"));
                    }
                }
                DailyStepAction::InvokeBridge { command, .. } if command == "league_sign_once" => {
                    if let Some(timeout_ms) = self.hub.arm_daily_reply() {
                        self.daily_event_deadline = Some(now + Duration::from_millis(timeout_ms));
                        let result = self.engine.as_ref().filter(|e| e.has_active_socket())
                            .ok_or_else(|| anyhow::anyhow!("服务器未连接"))
                            .and_then(|e| e.league_sign_once());
                        if let Err(err) = result {
                            self.daily_event_deadline = None;
                            self.hub.fail_live_daily(format!("未执行联盟报到。{err}"));
                        }
                    } else {
                        self.hub.fail_live_daily("缺少联盟报到确认步骤，未执行。");
                    }
                }
                DailyStepAction::InvokeBridge { .. } => {
                    self.hub.fail_live_daily("未配置可验证的回调，已停止。");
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
            if !has_socket || now.duration_since(started_at) >= QUEUE_BATTLE_TIMEOUT {
                let cooldown = dir.cooldown_ms;
                self.queue_in_flight = None;
                self.hub.suspend_queue("连接中断或结算超时，未自动重发");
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
                && (!has_socket || self.hub.is_connection_stale(now_ms, 90_000))
            {
                self.hub.suspend_queue("游戏未连接或心跳超时，请重新连接");
                self.logger.log_src(
                    LogLevel::Warn,
                    "queue",
                    "游戏未连接或 90 秒未收到服务器心跳，已暂停队列",
                );
                self.show_toast(self.hub.queue_snapshot().last_message);
                self.ui_dirty = true;
            } else if self.queue_checks_waiting() {
                // Run checks after cooldown so a long delay cannot expire the readings.
                return;
            } else if let Some(step) = self.hub.step_queue_or_refill(self.feedback.ride.authorized_id()) {
                let dir = match step {
                    Ok(dir) => dir,
                    Err(id) => {
                        self.auto_charge(id);
                        return;
                    }
                };
                let (ext, cmd_name, params) = dir.resolve_xt_command();
                if (dir.target_code.trim().is_empty() && dir.recorded_cmd.is_none())
                    || (ext == "ArenaExtension" && cmd_name == "16_24_A") {
                    self.hub.suspend_queue("缺少有效挑战目标，请停止并重新录制关卡");
                    return;
                }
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

    fn capture_user_screenshot(&mut self, explicit_path: Option<PathBuf>, stage_only: bool) {
        let save_path = explicit_path.unwrap_or_else(|| {
            self.paths
                .logs_dir
                .join("screenshots")
                .join(format!("aoqi_{}.png", unix_millis()))
        });

        if !stage_only {
            // Acquire the next composed frame after input handling. Calling render_frame
            // from an egui action would re-enter the UI pass and process input twice.
            if self.pending_window_capture.is_some() {
                self.show_toast("正在保存上一张截图".to_owned());
                return;
            }
            self.pending_window_capture = Some(save_path);
            self.window.request_redraw();
            return;
        }
        let result = if self.stage_load() != aoqi_ui::StageLoad::Ready
            || self.is_headless_paused()
            || (self.login_phase != LoginPhase::Idle && !self.hub.world_snapshot().player.logged_in)
        {
            Err(anyhow::anyhow!("游戏画面尚不可用，请先登录并恢复画面"))
        } else if let Some(engine) = self.engine.as_mut() {
            engine
                .capture_screenshot_png(Some(&save_path))
                .map(|(w, h, bytes)| (w, h, bytes.len()))
        } else {
            Err(anyhow::anyhow!("引擎未运行"))
        };

        self.finish_user_screenshot(&save_path, result);
    }

    pub(super) fn finish_user_screenshot(
        &mut self,
        save_path: &Path,
        result: anyhow::Result<(u32, u32, usize)>,
    ) {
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
                self.show_toast(format!("已保存截图 {name}"));
            }
            Err(err) => {
                self.logger
                    .log_src(LogLevel::Warn, "screenshot", format!("截图失败: {err}"));
                self.show_toast(format!("截图失败：{err}"));
            }
        }
    }

    fn reload_movie(&mut self, url_override: Option<String>) {
        self.end_ranked("游戏已关闭或重新加载");
        self.expire_ride(Instant::now(), false);
        if self.feedback.elite.active() { self.toggle_elite_watch(false); }
        let Some(engine) = self.engine.as_mut() else {
            self.start_or_restart_engine(false);
            return;
        };
        match engine.try_reload_movie(url_override) {
            Ok(()) => {
                self.reset_web_login();
                self.last_error_message = None;
                self.stage_texture_generation = 0;
                self.sync_stage_texture();
                self.show_toast("正在重新加载游戏…".to_owned());
            }
            Err(err) => {
                self.logger
                    .log_src(LogLevel::Error, "engine", format!("重载 SWF 失败: {err}"));
                self.show_toast(format!("重载失败：{err}"));
            }
        }
    }

    fn start_web_login(&mut self, url: String) {
        if self.login_session.is_some() {
            return;
        }
        let tmp_root = self.paths.data_dir.join("login_tmp");
        self.ui_app.state.login_full_page = !url.starts_with("https://account.100bt.com/game/auth/login");
        self.pending_login_url = Some(url.clone());
        match EmbeddedLoginSession::start(self.hwnd.unwrap_or_default(), &url, &tmp_root) {
            Ok(session) => {
                self.login_phase = LoginPhase::InProgress;
                self.login_status_text = "正在加载百田登录页…".to_owned();
                self.login_session = Some(session);
            }
            Err(err) => {
                self.login_phase = LoginPhase::Failed;
                self.login_status_text = format!("无法加载内置登录：{err}");
                self.logger
                    .log_src(LogLevel::Error, "auth", format!("启动内置登录失败: {err}"));
                self.show_toast(format!("无法加载内置登录：{err}"));
            }
        }
        self.ui_dirty = true;
    }

    pub(super) fn reset_web_login(&mut self) {
        self.login_backdrop = None;
        self.ui_app.state.login_backdrop = None;
        self.external_page = None;
        if let Some(mut session) = self.login_session.take() {
            session.cancel();
        }
        self.login_phase = LoginPhase::Idle;
        self.pending_login_url = None;
        self.login_status_text.clear();
    }

    fn cancel_web_login(&mut self) {
        // Keep the current movie's URL for retry. Changing account/movie clears it.
        if let Some(mut session) = self.login_session.take() {
            session.cancel();
        }
        self.login_phase = LoginPhase::Cancelled;
        self.login_status_text = "已取消登录".to_owned();
        self.show_toast("已关闭登录请求".to_owned());
        self.ui_dirty = true;
    }

    fn clear_saved_session(&mut self) {
        if self.login_session.is_some() {
            self.cancel_web_login();
        }
        let session_path = account_session_path(&self.paths, &self.settings.active_account_id);
        match self.cookie_jar.clear_and_delete(&session_path) {
            Ok(()) => {
                for key in [
                    "game_auth_sid",
                    "his_auth_sid",
                    "game_auth_web_login_sid",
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
        if target_id == self.settings.active_account_id { return; }
        if let Err(err) = self.try_switch_account(&target_id) {
            self.show_toast(format!("切换账号失败，已保留当前会话：{err:#}"));
        }
    }

    fn try_switch_account(&mut self, target_id: &str) -> anyhow::Result<()> {
        // Prepare every fallible dependency before touching the running player.
        let mut next = self.settings.clone();
        next.active_account_id = target_id.to_owned();
        if self.queue_auto_headless_applied {
            next.performance.headless_grind_0fps = self.queue_prev_headless;
        }
        let (lease, paths) = super::profile::ProfileLease::open(&self.paths, &mut next, self.profile.independent)?;
        let jar = CookieJarStore::load_encrypted(&account_session_path(&paths, target_id))?;
        let cache = AssetCache::open(paths.cache_dir.clone(), next.cache_max_mb.saturating_mul(1024 * 1024))?;
        let bridge = aoqi_compat::AoqiHostBridge::with_urls(
            &next.engine.referer, &next.engine.base_url, cache.clone(), self.logger.clone());
        bridge.sync_cookies(jar.all_cookies());
        let (hub, tap, rx) = super::profile::bind_session(&paths, &next, self.logger.clone());
        let mut old = self.settings.clone();
        if self.queue_auto_headless_applied {
            old.performance.headless_grind_0fps = self.queue_prev_headless;
        }
        self.profile.save(&self.paths, &old)?;
        if let Some(acc) = next.accounts.iter_mut().find(|a| a.id == target_id) {
            acc.last_used_ms = unix_millis();
        }
        lease.save(&paths, &next)?;
        if let Some(mut session) = self.login_session.take() { session.cancel(); }
        self.pending_login_url = None;
        self.login_phase = aoqi_ui::LoginPhase::Idle;
        self.login_status_text.clear();
        if let Some(engine) = &self.engine { engine.set_record_outbound_xt(false); }
        self.hub.pause_queue();
        self.hub.cancel_daily();
        self.hub.cancel_queued();
        self.stop_engine();
        let _ = self.cache.flush_index();
        self.cookie_jar = jar;
        self.cache = cache;
        self.bridge = bridge;
        self.packet_rx = rx;
        self.packet_tap = tap;
        self.hub = hub;
        self.paths = paths;
        self.settings = next;
        self.profile = lease;
        self.reset_profile_view();
        self.update_active_account_session_badge();
        self.apply_settings_to_runtime();
        self.start_or_restart_engine(true);
        if self.engine.is_some() {
            self.show_toast(format!("已切换至账号 {target_id}，旧账号的队列不会继续执行"));
        }
        Ok(())
    }

    fn add_account(&mut self, display_name: String, notes: String) {
        if self.profile.independent {
            self.show_toast("请在主窗口管理账号列表".into());
            return;
        }
        let base_id = sanitize_account_id(&display_name);
        let mut candidate = if base_id == "default" {
            format!("acc_{}", self.settings.accounts.len() + 1)
        } else {
            base_id
        };
        let mut suffix = 2u32;
        while self.settings.accounts.iter().any(|a| a.id.eq_ignore_ascii_case(&candidate))
            || self.paths.account_profile_dir(&candidate).exists() {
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
        if let Err(e) = self.profile.save(&self.paths, &self.settings) {
            self.settings.accounts.pop();
            self.show_toast(format!("未能保存账号列表：{e}"));
            return;
        }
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
        if self.profile.independent || self.settings.active_account_id == account_id {
            self.show_toast("请在主窗口切换到其它账号后再移除此项".into());
            return;
        }
        let Some(index) = self.settings.accounts.iter().position(|a| a.id == account_id) else {
            self.show_toast("账号不在列表中".to_owned());
            return;
        };
        let entry = self.settings.accounts.remove(index);
        if let Err(e) = self.profile.save(&self.paths, &self.settings) {
            self.settings.accounts.insert(index, entry);
            self.show_toast(format!("未能保存账号列表：{e}"));
            return;
        }
        self.show_toast(format!("已从列表移除 {account_id}，本地数据仍保留"));
    }

    fn launch_isolated_account(&mut self, account_id: &str) {
        let target_id = sanitize_account_id(account_id);
        if target_id == self.settings.active_account_id {
            self.show_toast("该账号已在当前窗口运行，请选择其它账号".into());
            return;
        }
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
                    if let Err(e) = self.profile.save(&self.paths, &self.settings) {
                        self.show_toast(format!("已载入配置，但未能保存：{e}"));
                        return;
                    }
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
                if let Err(e) = self.profile.save(&self.paths, &self.settings) {
                    self.show_toast(format!("已载入配置，但未能保存：{e}"));
                    return;
                }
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

    fn queue_checks_waiting(&mut self) -> bool {
        if self.hub.queue_snapshot().state != QueueRunState::Running {
            return false;
        }
        let needs_lineup = self.hub.queue_needs_lineup();
        if self.lineup_write_pending() || self.feedback.waiting("PJXExtension", "2_1_18") {
            return true;
        }
        let needs_ride = self.hub.queue_ride_target().is_some();
        if std::mem::take(&mut self.feedback.queue_checks_due) {
            if needs_lineup {
                self.hub.discard_lineup();
                if !self.feedback.waiting("PJXExtension", "2_2_10") {
                    self.submit_action("核对出战阵容", "PJXExtension", "2_2_10", json!({}));
                }
            }
            if needs_ride {
                self.refresh_rides();
            }
        }
        (needs_lineup && self.feedback.waiting("PJXExtension", "2_2_10"))
            || self.feedback.ride.busy()
    }

    pub(super) fn lineup_write_pending(&self) -> bool {
        self.feedback.waiting("PJXExtension", "2_2_11")
            || self.feedback.bag.is_some()
            || self.feedback.waiting("PJXExtension", "2_1_11")
    }

    pub(super) fn confirm_cost(&mut self, question: &str) -> bool {
        if !self.engine.as_ref().is_some_and(|e| e.has_active_socket()) {
            self.show_toast("请先登录并进入服务器".into());
            return false;
        }
        self.confirm_local(question)
    }

    fn confirm_local(&self, question: &str) -> bool {
        let owner=self.tool_window.as_ref().and_then(|tw|tw.hwnd).or(self.hwnd).unwrap_or(0);
        aoqi_win32::dialogs::confirm(owner, "核对操作",question)
    }

    fn pick_file(&mut self, kind: aoqi_ui::state::LocalFile) {
        use aoqi_ui::state::LocalFile::*;
        let (title, pattern) = match kind {
            MyPuraSettings => ("选择 MyPura 设置", "*.json"),
            LegacyIni => ("选择旧版配置", "*.ini"),
            Replay => ("打开战报", "*.json"),
            FormationLibrary => ("导入阵型库", "*.json"),
            Poster => ("选择战前海报", "*.png;*.jpg;*.jpeg"),
            Background => ("选择名片背景", "*.png;*.jpg;*.jpeg"),
            BattleScene => ("选择战斗场景图片", "*.png;*.jpg;*.jpeg"),
        };
        let owner = self.tool_window.as_ref().and_then(|tw| tw.hwnd).or(self.hwnd).unwrap_or(0);
        match aoqi_win32::dialogs::choose_file(owner, title, pattern) {
            Ok(Some(path)) => {
                let value = path.to_string_lossy().to_string();
                match kind {
                    Replay => {
                        self.ui_app.state.replay_path_input = value.clone();
                        self.load_replay_from_path(&value);
                    }
                    FormationLibrary => {
                        let result = std::fs::read_to_string(&path).map_err(|err| err.to_string())
                            .and_then(|data| self.hub.import_formations_json(&data).map_err(|err| err.to_string()));
                        match result {
                            Ok(n) => {
                                self.formations = self.hub.list_formations();
                                self.show_toast(format!("已导入 {n} 个阵型"));
                            }
                            Err(err) => self.show_toast(format!("导入失败：{err}")),
                        }
                    }
                    MyPuraSettings => self.ui_app.state.mypura_import_path = value,
                    LegacyIni => self.ui_app.state.legacy_ini_import_path = value,
                    Poster => self.settings.game.poster_path = value,
                    Background => self.settings.game.background_path = value,
                    BattleScene => match aoqi_engine::battle_scene_dimensions(&path) {
                        Ok((w, h)) => {
                            self.settings.game.battle_scene_path = value;
                            self.show_toast(format!("已选 {w}×{h} 图片，保存后下次加载战斗背景时应用"));
                        }
                        Err(e) => self.show_toast(format!("无法使用该战斗背景：{e}")),
                    },
                }
            }
            Ok(None) => {}
            Err(err) => self.show_toast(err.to_string()),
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
                if let Err(err) = self.hub.save_replay(bid, json_text) {
                    self.show_toast(format!("战报已解析，保存失败：{err}"));
                    return;
                }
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
        self.sync_visual_rules();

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
        self.end_ranked("游戏已关闭或重新加载");
        if self.feedback.elite.active() { self.toggle_elite_watch(false); }
        self.reset_web_login();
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
