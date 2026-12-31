//! Pure-Rust MyPura-parity automation engine for Aoqi Legend:
//!
//! - [`battle_analyzer`]: official `1019_1_0` battle replay analysis, bounded
//!   [`ReplayStore`], persistent [`FormationLibrary`], and [`StrategyMatcher`].
//! - [`daily`]: 12-item MyPura daily preset state machine ([`DailyEngine`])
//!   with idempotency keys, bounded retries, pause/resume, and cancellation.
//! - [`queue`]: multi-stage grind [`QueueScheduler`] with per-stage backoff,
//!   0-FPS headless coordination, completion triggers, and atomic crash-safe
//!   checkpoint recovery.
//! - [`world`]: read-only live [`WorldStateStore`] consuming observed SmartFox
//!   `XtPacket` streams.
//! - [`hub`]: thread-safe [`AutomationHub`] uniting the priority command queue
//!   and all automation subsystems.

pub mod battle_analyzer;
pub mod daily;
pub mod error;
pub mod evolution;
pub mod elite;
pub mod hub;
pub mod queue;
mod story;
pub mod world;

pub use battle_analyzer::{
    analyze_battle_json, analyze_battle_packet, parse_damage_deltas, FormationLibrary,
    ReplayEntry, ReplayStore, StrategyCriteria, StrategyMatchResult, StrategyMatcher,
    DEFAULT_MAX_REPLAYS, FORMATIONS_FILE_NAME,
};
pub use daily::{build_actions_for_item, hunt_confirmed, DailyEngine, DailyStepAction, MAX_DAILY_STEP_RETRIES};
pub use error::AutomationError;
pub use hub::{AutomationHub, MAX_PENDING_COMMANDS_PER_TIER, RECENT_COMMAND_CAP};
pub use queue::{
    build_auto_recovery_xt, build_formation_apply_xt, build_restore_xt,
    evaluate_stage_stop_condition, QueueCheckpoint, QueueDirective, QueueScheduler,
    QUEUE_CHECKPOINT_FILE_NAME, QUEUE_CHECKPOINT_VERSION,
};
pub use world::{
    ArenaInfo, SignInInfo, WorldStateStore, WorldUpdateKind, MAX_WORLD_MAILS, MAX_WORLD_MATERIALS,
    MAX_WORLD_TASKS,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use aoqi_config::RuntimePaths;
    use aoqi_protocol::{
        AutomationCommand, CommandPriority, DailyItemId, DailyPresetConfig, FormationSlot,
        FormationSpec, GrindAction, PacketDirection, QueueConfig, QueueRunState, QueueStage,
        StrategyConfig, TaskRunStatus, XtPacket,
    };
    use aoqi_telemetry::Logger;
    use serde_json::json;

    use super::*;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(tag: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aoqi_automation_{tag}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    /// Embedded official-schema Aoqi `1019_1_0` battle replay fixture covering
    /// multi-hit `att_hps`, shield damage `att_shps`, positive heals (ignored),
    /// crits, blocks, comma-separated `abs`, and `br.win`.
    const EMBEDDED_BATTLE_FIXTURE: &str = r#"{
        "_cmd": "1019_1_0",
        "ai": 4807,
        "br": {
            "abs": "200066,6785,200064,30098,500074",
            "bi": 9988776655,
            "win": 1,
            "fr": [
                {
                    "bfn": 0,
                    "isf": true,
                    "pan": "测试玩家A",
                    "pbn": "守关Boss-1",
                    "rl": [
                        {
                            "cci": 2523,
                            "cpi": 1001,
                            "cpn": "测试玩家A",
                            "cti": 0,
                            "si": 206562,
                            "trl": [
                                {
                                    "tci": 100001,
                                    "ishit": true,
                                    "iscr": true,
                                    "isbl": false,
                                    "tn": {
                                        "att_hps": "-100000,-250000,50000",
                                        "att_shps": "-50000,0"
                                    }
                                }
                            ]
                        },
                        {
                            "cci": 100001,
                            "cpi": 1,
                            "cpn": "守关Boss-1",
                            "cti": 1,
                            "si": 207534,
                            "trl": [
                                {
                                    "tci": 2523,
                                    "ishit": true,
                                    "iscr": false,
                                    "isbl": true,
                                    "tn": {
                                        "att_hps": "-80000",
                                        "att_shps": "-20000"
                                    }
                                }
                            ]
                        }
                    ]
                },
                {
                    "bfn": 1,
                    "isf": false,
                    "pan": "",
                    "pbn": "",
                    "rl": []
                }
            ]
        }
    }"#;

    fn make_xt(ext: &str, cmd: &str, params: serde_json::Value, ts: u64) -> XtPacket {
        XtPacket {
            direction: PacketDirection::Inbound,
            ext: ext.to_owned(),
            cmd: cmd.to_owned(),
            room_id: Some(1),
            params,
            raw_preview: String::new(),
            timestamp_ms: ts,
        }
    }

    // -------------------------------------------------------------------------
    // 1. Battle Analyzer Tests (Embedded Fixture + Real 222.json / 233.json)
    // -------------------------------------------------------------------------

    #[test]
    fn battle_analyzer_parses_embedded_fixture_with_multihit_and_shield_damage() {
        let summary = analyze_battle_json(EMBEDDED_BATTLE_FIXTURE).expect("parse fixture");
        assert_eq!(summary.battle_id, 9_988_776_655);
        assert_eq!(summary.cmd, "1019_1_0");
        assert_eq!(summary.activity_id, Some(4807));
        assert_eq!(summary.player_a, "测试玩家A");
        assert_eq!(summary.player_b, "守关Boss-1");
        assert_eq!(summary.rounds, 2);
        assert_eq!(summary.total_actions, 2);
        // Side A dealt 100k + 250k + 50k shield = 400k (positive +50k heal ignored!)
        assert_eq!(summary.total_damage_dealt_a, 400_000);
        // Side B dealt 80k + 20k shield = 100k
        assert_eq!(summary.total_damage_dealt_b, 100_000);
        assert_eq!(summary.crit_hits, 1);
        assert_eq!(summary.block_hits, 1);
        assert_eq!(summary.win_flag, Some(1));
        assert_eq!(summary.buff_pool_count, 5);
        assert_eq!(summary.turn_log.len(), 2);
        assert_eq!(summary.turn_log[0].actor_side, 0);
        assert_eq!(summary.turn_log[0].total_damage, 400_000);
        assert!(summary.turn_log[0].had_crit);
        assert!(!summary.turn_log[0].had_block);
        assert_eq!(summary.turn_log[1].actor_side, 1);
        assert_eq!(summary.turn_log[1].total_damage, 100_000);
        assert!(!summary.turn_log[1].had_crit);
        assert!(summary.turn_log[1].had_block);
    }

    #[test]
    fn battle_analyzer_parses_smartfox_envelope_and_rejects_bad_payloads() {
        let wrapped = json!({
            "t": "xt",
            "b": {
                "x": "BattleExtension",
                "c": "1019_1_0",
                "r": 1,
                "o": serde_json::from_str::<serde_json::Value>(EMBEDDED_BATTLE_FIXTURE).unwrap()
            }
        })
        .to_string();

        let summary = analyze_battle_json(&wrapped).expect("parse wrapped xt envelope");
        assert_eq!(summary.battle_id, 9_988_776_655);
        assert_eq!(summary.total_damage_dealt_a, 400_000);

        assert!(analyze_battle_json("   ").is_err());
        assert!(analyze_battle_json("not json").is_err());
        assert!(analyze_battle_json(r#"{"_cmd":"6_0","tasks":[]}"#).is_err());
        assert_eq!(parse_damage_deltas(Some("0, +100, -50, bad, -25")), 75);
        assert_eq!(parse_damage_deltas(None), 0);
    }

    #[test]
    fn integration_parse_real_official_222_json_if_present() {
        let path = Path::new(r"e:\MY aoqi\myaoqipro_windows-3.4.0\222.json");
        if !path.exists() {
            return;
        }

        let summary = ReplayStore::summarize_file(path).expect("parse real 222.json");
        assert_eq!(summary.cmd, "1019_1_0");
        assert_eq!(summary.activity_id, Some(4807));
        assert_eq!(summary.battle_id, 43_274_406_992);
        assert_eq!(summary.player_a, "开心飞蛾");
        assert_eq!(summary.player_b, "1-1");
        assert_eq!(summary.rounds, 4);
        assert_eq!(summary.total_actions, 56);
        assert_eq!(summary.buff_pool_count, 68);
        assert_eq!(summary.win_flag, Some(1));
        assert_eq!(summary.crit_hits, 9);
        assert_eq!(summary.block_hits, 12);
        assert_eq!(summary.total_damage_dealt_a, 3_757_030);
        assert_eq!(summary.total_damage_dealt_b, 35_521_300);
        assert_eq!(summary.turn_log.len(), 56);
        assert_eq!(summary.survival_a, Some(aoqi_protocol::TeamSurvival { alive: 0, total: 7 }));
        assert_eq!(summary.survival_b, Some(aoqi_protocol::TeamSurvival { alive: 7, total: 8 }));
        assert_eq!(summary.victory_a, Some(false));
    }

    #[test]
    fn integration_parse_real_official_233_json_if_present() {
        let path = Path::new(r"e:\MY aoqi\myaoqipro_windows-3.4.0\233.json");
        if !path.exists() {
            return;
        }

        let summary = ReplayStore::summarize_file(path).expect("parse real 233.json");
        assert_eq!(summary.cmd, "1019_1_0");
        assert_eq!(summary.activity_id, Some(5791));
        assert_eq!(summary.battle_id, 43_628_605_118);
        assert_eq!(summary.player_a, "开心飞蛾");
        assert_eq!(summary.player_b, "1");
        assert_eq!(summary.rounds, 4);
        assert_eq!(summary.total_actions, 70);
        assert_eq!(summary.buff_pool_count, 66);
        assert_eq!(summary.win_flag, Some(1));
        assert_eq!(summary.crit_hits, 15);
        assert_eq!(summary.block_hits, 19);
        assert_eq!(summary.total_damage_dealt_a, 50_517_906);
        assert_eq!(summary.total_damage_dealt_b, 53_536_540);
        assert_eq!(summary.turn_log.len(), 70);
        assert_eq!(summary.survival_a, Some(aoqi_protocol::TeamSurvival { alive: 0, total: 7 }));
        assert_eq!(summary.survival_b, Some(aoqi_protocol::TeamSurvival { alive: 8, total: 8 }));
        assert_eq!(summary.victory_a, Some(false));
    }

    // -------------------------------------------------------------------------
    // 2. ReplayStore, FormationLibrary, and StrategyMatcher Tests
    // -------------------------------------------------------------------------

    #[test]
    fn replay_store_saves_lists_loads_and_enforces_max_cap() {
        let dir = temp_test_dir("replay_store");
        let store = ReplayStore::with_max_replays(&dir, 3);

        for id in 101..=105 {
            let payload = EMBEDDED_BATTLE_FIXTURE.replace("9988776655", &id.to_string());
            let saved = store.save_replay(id, &payload).expect("save replay");
            assert!(saved.ends_with(format!("{id}.json")));
        }

        let entries = store.list_replays().expect("list replays");
        assert_eq!(entries.len(), 3, "cap of 3 replays must be enforced");
        assert!(entries.iter().any(|e| e.battle_id == Some(105)));

        let loaded = store
            .load_and_summarize(&entries[0].path)
            .expect("load saved replay");
        assert_eq!(loaded.cmd, "1019_1_0");
        assert_eq!(loaded.total_damage_dealt_a, 400_000);

        // Also test importing real 222.json if available on disk.
        let real_222 = Path::new(r"e:\MY aoqi\myaoqipro_windows-3.4.0\222.json");
        if real_222.exists() {
            let (imported_path, imported_summary) =
                store.import_file(real_222).expect("import real 222.json");
            assert!(imported_path.ends_with("43274406992.json"));
            assert_eq!(imported_summary.activity_id, Some(4807));
            assert_eq!(store.list_replays().unwrap().len(), 3);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formation_library_persists_crud_and_json_import_export() {
        let dir = temp_test_dir("formations");
        let mut lib = FormationLibrary::in_dir(&dir);
        assert_eq!(lib.load().expect("load missing file"), 0);

        let f1 = FormationSpec {
            name: "破阵一队".to_owned(),
            tag: "boss".to_owned(),
            slots: vec![
                FormationSlot {
                    slot_index: 0,
                    pet_id: 2523,
                    pet_name: "浮世香颂·希望".to_owned(),
                    power: 42000,
                },
                FormationSlot {
                    slot_index: 1,
                    pet_id: 2582,
                    pet_name: "雍华绮羽·女帝".to_owned(),
                    power: 45000,
                },
            ],
            notes: "高爆发破盾".to_owned(),
        };
        assert!(lib.add(f1.clone()));
        // Adding same name updates in place.
        let mut f1_updated = f1.clone();
        f1_updated.notes = "更新后的备注".to_owned();
        assert!(!lib.add(f1_updated));
        assert_eq!(lib.len(), 1);
        lib.save().expect("save formations.json");

        let exported = lib.export_json().expect("export json");

        // Reload in a fresh instance from disk.
        let mut reloaded = FormationLibrary::in_dir(&dir);
        assert_eq!(reloaded.load().expect("reload"), 1);
        assert_eq!(reloaded.get("破阵一队").unwrap().notes, "更新后的备注");

        // A bad last entry must not change the earlier entry on a partial import.
        let mut changed = f1.clone();
        changed.notes.clear();
        let mut invalid = f1.clone();
        invalid.slots[1].slot_index = 0;
        assert!(reloaded.import_json(&serde_json::to_string(&[changed, invalid]).unwrap()).is_err());
        assert_eq!(reloaded.export_json().unwrap(), exported);

        // Import single JSON object + remove.
        let single_json = serde_json::to_string(&FormationSpec {
            name: "竞技速攻".to_owned(),
            tag: "arena".to_owned(),
            slots: vec![],
            notes: "一回合清场".to_owned(),
        })
        .unwrap();
        assert_eq!(reloaded.import_json(&single_json).unwrap(), 1);
        assert_eq!(reloaded.len(), 2);

        let removed = reloaded.remove("破阵一队").expect("remove");
        assert_eq!(removed.name, "破阵一队");
        assert_eq!(reloaded.len(), 1);

        // Re-import exported array merges cleanly.
        assert_eq!(reloaded.import_json(&exported).unwrap(), 1);
        assert_eq!(reloaded.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn strategy_matcher_evaluates_exclusions_win_only_activity_and_autosave() {
        let mut summary = analyze_battle_json(EMBEDDED_BATTLE_FIXTURE).unwrap();

        // Matching win + activity filter + auto_save enabled.
        let cfg = StrategyConfig {
            last_type: Some("activity:4807".to_owned()),
            last_name: "默认策略".to_owned(),
            sort: 0,
            exclusions: vec!["banned_boss".to_owned()],
            auto_save_matched_replays: true,
        };
        let matcher = StrategyMatcher::new(cfg.clone()).win_only(true);
        assert!(!matcher.evaluate(&summary).matched, "no final HP in fixture");
        summary.victory_a = Some(true);
        let res = matcher.evaluate(&summary);
        assert!(res.matched);
        assert!(res.should_save_replay);

        // Activity mismatch rejects.
        let wrong_act = StrategyMatcher::new(StrategyConfig::default()).activity_ids([9999]);
        assert!(!wrong_act.evaluate(&summary).matched);

        // Exclusion matching opponent name rejects.
        let mut ex_cfg = cfg.clone();
        ex_cfg.exclusions.push("守关Boss".to_owned());
        let ex_res = StrategyMatcher::new(ex_cfg).evaluate(&summary);
        assert!(!ex_res.matched);
        assert!(!ex_res.should_save_replay);

        // Exclusion matching skill id rejects.
        let mut skill_ex = StrategyConfig::default();
        skill_ex.exclusions.push("206562".to_owned());
        assert!(!StrategyMatcher::new(skill_ex).evaluate(&summary).matched);

        // Matched but auto_save_matched_replays = false => matched=true, should_save=false.
        let mut no_save_cfg = StrategyConfig::default();
        no_save_cfg.auto_save_matched_replays = false;
        let no_save_res = StrategyMatcher::new(no_save_cfg).evaluate(&summary);
        assert!(no_save_res.matched);
        assert!(!no_save_res.should_save_replay);

        // Win-only rejects a confirmed loss.
        let mut lost = summary.clone();
        lost.victory_a = Some(false);
        let win_only = StrategyMatcher::new(StrategyConfig::default()).win_only(true);
        assert!(!win_only.evaluate(&lost).matched);
    }

    // -------------------------------------------------------------------------
    // 3. DailyEngine State Machine Tests
    // -------------------------------------------------------------------------

    #[test]
    fn daily_state_machine_advances_all_19_plans_with_fixture_replies() {
        let mut engine = DailyEngine::new();
        let mut preset = DailyPresetConfig::default();
        assert_eq!(preset.items.len(), 12);
        preset.items = DailyItemId::ALL.to_vec();

        engine.start(preset);
        let initial = engine.snapshot();
        assert!(initial.active);
        assert_eq!(initial.total, 19);

        let mut executed_items = Vec::new();
        let mut expected_ext = String::new();
        let mut guard = 0usize;
        while let Some((item, action)) = engine.next_action() {
            guard += 1;
            assert!(guard < 300, "infinite loop guard");
            if executed_items.last().copied() != Some(item) {
                executed_items.push(item);
            }
            // Calling next_action while a step is in-flight must return None.
            assert!(engine.next_action().is_none());

            match action {
                DailyStepAction::WaitEvent { expected_cmd, .. } => {
                    let data = match expected_cmd.as_str() {
                        "1015_2A" | "1015_2B" => json!({"leagueId": 1}),
                        "1015_1_1" => json!({"ihs": true, "wsc": 3}),
                        "1008_20170623_dt_0" => json!({"active": 90}),
                        "16_24_A" => json!({"chances": 2}),
                        "62_1" => json!({"mails": []}),
                        "6_0" => json!({"tl": [{"tid": 1, "s": 1}]}),
                        _ => json!({"ok": true}),
                    };
                    let pkt = make_xt(&expected_ext, &expected_cmd, data, 1000);
                    assert!(engine.on_packet(&pkt));
                }
                DailyStepAction::SendXt { ext, .. } => {
                    expected_ext = ext;
                    engine.on_action_result(true, "sent".to_owned());
                }
                DailyStepAction::InvokeBridge { command, .. } => {
                    assert_eq!(item, DailyItemId::Hunt);
                    assert_eq!(command, "hunt_once");
                    assert_eq!(engine.arm_reply(1000), Some(6_000));
                    assert!(engine.on_packet(&make_xt(
                        "UserExtension", "2_4_B", json!({"sgms": 1, "exp": 10}), 1001,
                    )));
                }
                _ => engine.on_action_result(true, "ok".to_owned()),
            }
        }

        let done = engine.snapshot();
        assert!(!done.active);
        assert_eq!(done.completed, 19);
        assert_eq!(done.failed, 0);
        assert_eq!(executed_items.len(), 19);
        for item in DailyItemId::ALL {
            assert!(engine.is_item_completed_in_run(item));
        }
    }

    #[test]
    fn daily_engine_enforces_idempotency_and_deduplicates_items() {
        let mut engine = DailyEngine::new();
        let mut preset = DailyPresetConfig::default();
        preset.items = vec![
            DailyItemId::Sign,
            DailyItemId::Sign,
            DailyItemId::Lucky,
            DailyItemId::Sign,
        ];
        engine.start(preset);

        let snap = engine.snapshot();
        assert_eq!(snap.total, 2, "duplicate daily items must be deduplicated");
        assert!(engine.idempotency_key_for(DailyItemId::Sign).is_some());

        // Mark Lucky as already claimed before reaching it.
        engine.mark_item_already_claimed(DailyItemId::Lucky);

        // Execute Sign to completion.
        while let Some((item, _)) = engine.next_action() {
            assert_eq!(item, DailyItemId::Sign);
            engine.on_action_result(true, "done".to_owned());
        }

        let fin = engine.snapshot();
        assert!(!fin.active);
        assert_eq!(fin.completed, 1);
        assert_eq!(fin.items[0].status, TaskRunStatus::Succeeded);
        assert_eq!(fin.items[1].status, TaskRunStatus::Skipped);
    }

    #[test]
    fn daily_engine_retries_bounded_to_2_then_marks_failed_and_advances() {
        let mut engine = DailyEngine::new();
        let mut preset = DailyPresetConfig::default();
        preset.items = vec![DailyItemId::FossilSell, DailyItemId::Treasure];
        engine.start(preset);

        // Initial attempt + 2 retries = 3 failures before advancing.
        for attempt in 1..=3 {
            let (item, _) = engine.next_action().expect("emit failing step");
            assert_eq!(item, DailyItemId::FossilSell);
            engine.on_action_result(false, format!("timeout #{attempt}"));
        }

        let mid = engine.snapshot();
        assert!(mid.active);
        assert_eq!(mid.failed, 1);
        assert_eq!(mid.items[0].status, TaskRunStatus::Failed);
        assert_eq!(mid.items[0].attempts, 3);

        // Next action must safely advance to Treasure!
        let (next_item, _) = engine.next_action().expect("advance to Treasure");
        assert_eq!(next_item, DailyItemId::Treasure);
        engine.on_action_result(true, "ok".to_owned());
        while let Some((item, _)) = engine.next_action() {
            assert_eq!(item, DailyItemId::Treasure);
            engine.on_action_result(true, "ok".to_owned());
        }

        let fin = engine.snapshot();
        assert!(!fin.active);
        assert_eq!(fin.completed, 1);
        assert_eq!(fin.failed, 1);
    }

    #[test]
    fn daily_engine_pause_resume_and_cancel_preserve_completed_items() {
        let mut engine = DailyEngine::new();
        let mut preset = DailyPresetConfig::default();
        preset.items = vec![DailyItemId::Lucky, DailyItemId::Wheel, DailyItemId::Duel];
        engine.start(preset);

        // Complete Lucky (all steps in GiftBoxExtension 98_1 / 98_2 flow).
        let lucky_steps = build_actions_for_item(DailyItemId::Lucky, &DailyPresetConfig::default()).len();
        for _ in 0..lucky_steps {
            let (item, _) = engine.next_action().unwrap();
            assert_eq!(item, DailyItemId::Lucky);
            engine.on_action_result(true, "ok".to_owned());
        }

        // Pause before Wheel.
        engine.pause();
        assert!(engine.snapshot().paused);
        assert!(engine.next_action().is_none());

        // Resume and start Wheel step 1.
        engine.resume();
        let (item, _) = engine.next_action().unwrap();
        assert_eq!(item, DailyItemId::Wheel);

        // Cancel mid-run.
        engine.cancel();
        let snap = engine.snapshot();
        assert!(!snap.active);
        assert!(!snap.paused);
        assert!(engine.next_action().is_none());
        assert_eq!(snap.items[0].status, TaskRunStatus::Succeeded);
        assert_eq!(snap.items[1].status, TaskRunStatus::Cancelled);
        assert_eq!(snap.items[2].status, TaskRunStatus::Cancelled);
    }

    // -------------------------------------------------------------------------
    // 4. QueueScheduler & Crash-Safe Checkpoint Persistence Tests
    // -------------------------------------------------------------------------

    #[test]
    fn survival_uses_last_hp_after_resurrection_not_damage_or_flag() {
        use aoqi_protocol::{QueueStopCondition, TeamSurvival};
        let mut fixture = json!({
            "_cmd": "1019_1_0",
            "br": {"bi": 1, "win": 0, "or": {"team":[
                {"id":0,"players":[{"cts":[{"id":10},{"id":11}]}]},
                {"id":1,"players":[{"cts":[{"id":10}]}]}
            ]},"fr":[{"rl":[
                {"cti":1,"cci":10,"cn":{"ahp":1},"trl":[
                    {"tti":0,"tci":10,"tn":{"ahp":0,"att_hps":"-999"}},
                    {"tti":0,"tci":11,"tn":{"ahp":1}}
                ]},
                {"cti":0,"cci":10,"cn":{"ahp":10},"trl":[
                    {"tti":1,"tci":10,"tn":{"ahp":0}}
                ]}
            ]}]}
        });
        let mut stage = QueueStage::new("存活", GrindAction::Run, "test");
        stage.stop_condition = QueueStopCondition::AliveExpr;
        stage.condition_expr = "全活".into();
        let s = analyze_battle_json(&fixture.to_string()).unwrap();
        assert_eq!(s.survival_a, Some(TeamSurvival { alive: 2, total: 2 }));
        assert_eq!(s.victory_a, Some(true));
        assert_eq!(s.total_damage_dealt_b, 999);
        assert!(evaluate_stage_stop_condition(&stage, Some(&s), true, &[], 1).0);
        fixture["br"]["fr"][0]["rl"][1]["cn"] = json!({});
        let missing = analyze_battle_json(&fixture.to_string()).unwrap();
        assert!(missing.survival_a.is_none());
        assert_eq!(missing.victory_a, None);
        stage.condition_expr = "全死".into();
        assert!(!evaluate_stage_stop_condition(&stage, Some(&missing), false, &[], 1).0);
        let mut q = QueueScheduler::in_memory();
        q.start(QueueConfig { stages: vec![stage], ..Default::default() });
        q.step().unwrap();
        q.on_battle_summary(&missing, &[]);
        assert_eq!(q.snapshot().state, QueueRunState::Failed);
        assert!(q.step().is_none());
    }

    #[test]
    fn imported_and_recorded_stages_cannot_replay_manual_writes() {
        for target in ["RideExtension/ride_charge", "ShopExtension/cultivation_shop_buy",
            "ShopExtension/cultivation_shop_info", "TimelinessActExtension/1008_20260313_es_0",
            "UserExtension/2_4_B", "UserExtension/2_4_N", "UserExtension/2_4_T",
            "LeagueExtension/1015_1_2", "LeagueExtension/1015_1_3", "LeagueExtension/1015_1_4",
            "UserExtension/2_1_12", "PJXExtension/2_2_11"] {
            let mut q = QueueScheduler::in_memory();
            let mut stage = QueueStage::new("误录", GrindAction::Run, target);
            q.start(QueueConfig { stages: vec![stage.clone()], ..Default::default() });
            assert!(q.step().is_none());
            assert_eq!(q.snapshot().state, QueueRunState::Failed);
            let (ext, cmd) = target.split_once('/').unwrap();
            stage.target_code = "test".into();
            stage.recorded_ext = Some(ext.into());
            stage.recorded_cmd = Some(cmd.into());
            q.start(QueueConfig { stages: vec![stage], ..Default::default() });
            assert!(q.step().is_none());
        }
    }

    #[test]
    fn configured_lineup_requires_current_positions_and_rejects_stale_or_failed_refresh() {
        let dir = temp_test_dir("queue_live_lineup");
        let hub = AutomationHub::new(&dir, dir.join("replays"), Logger::in_memory());
        let mut stage = QueueStage::new("阵容核对", GrindAction::Run, "test");
        let now = aoqi_telemetry::unix_millis();
        let reply = |ps, ts| make_xt("PJXExtension", "2_2_10", json!({
            "fis":{"cfid":2,"fl":[{"id":2,"ps":ps}]}
        }), ts);
        let saved = world::formation_from_reply(&reply("42#-1#51", now)).unwrap();
        stage.formation_name = Some(saved.name.clone());
        hub.add_formation(saved).unwrap();
        hub.start_queue(QueueConfig { stages: vec![stage], ..Default::default() });
        assert!(hub.queue_needs_lineup());
        for packet in [
            reply("42#-1#51", now - 31_000),
            reply("42#51", now - 900),
            reply("51#-1#42", now - 800),
        ] {
            hub.observe_packet(&packet);
            hub.resume_queue();
            assert!(hub.step_queue().is_none());
        }
        hub.observe_packet(&reply("42#-1#51", now - 100));
        hub.observe_packet(&make_xt("PJXExtension", "2_2_10", json!({"success":false}), now - 10));
        hub.observe_packet(&reply("42#-1#51", now - 100));
        hub.resume_queue();
        assert!(hub.step_queue().is_none());
        hub.observe_packet(&reply("42#-1#51", now));
        hub.resume_queue();
        assert!(hub.step_queue().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ride_preflight_never_begins_a_battle_before_refill() {
        let dir = temp_test_dir("ride_preflight");
        let hub = AutomationHub::new(&dir, dir.join("replays"), Logger::in_memory());
        let stage = QueueStage::new("试跑", GrindAction::Run, "test");
        hub.start_queue(QueueConfig {
            stages: vec![stage], ride_id: 77, auto_ride_charge: true,
            ride_refill_limit: 1, ..Default::default()
        });
        let now = aoqi_telemetry::unix_millis();
        let rides = |balance, ts| make_xt("RideExtension", "129_0",
            json!({"rc":[{"i":77, "c":2, "t":balance, "lc":1}]}), ts);
        hub.observe_packet(&rides(0, now - 100));
        assert_eq!(hub.step_queue_or_refill(Some(77)), Some(Err(77)));
        assert_eq!(hub.queue_snapshot().total_runs, 0);
        hub.observe_packet(&rides(10, now - 80));
        assert!(matches!(hub.step_queue_or_refill(Some(77)), Some(Ok(_))));
        assert!(hub.step_queue_or_refill(Some(77)).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn guarded_queue_needs_fresh_ride_list_and_never_charges_on_its_own() {
        let dir = temp_test_dir("queue_ride");
        let hub = AutomationHub::new(&dir, dir.join("replays"), Logger::in_memory());
        let mut stage = QueueStage::new("试跑", GrindAction::Run, "test");
        stage.repeat = 3;
        hub.start_queue(QueueConfig {
            stages: vec![stage], ride_id: 77, auto_ride_charge: true, ..Default::default()
        });
        assert_eq!(hub.queue_ride_target(), Some(77));
        assert!(hub.step_queue().is_none());
        let now = aoqi_telemetry::unix_millis();
        let rides = |balance, ts| make_xt("RideExtension", "ride_list",
            json!({"rides":[{"id":77,"charges":balance},{"id":88,"charges":22}]}), ts);
        hub.observe_packet(&rides(4, now - 40_000));
        hub.resume_queue();
        assert!(hub.step_queue().is_none());
        hub.observe_packet(&rides(0, now - 20));
        hub.resume_queue();
        assert!(hub.step_queue().is_none());
        assert!(hub.queue_snapshot().last_message.contains("已耗尽"));
        hub.observe_packet(&rides(3, now - 10));
        hub.resume_queue();
        assert!(hub.step_queue().is_some());
        hub.observe_packet(&make_xt("BattleExtension", "1019_1_0", json!({}), now - 5));
        hub.on_queue_battle_result(true);
        assert!(hub.step_queue().is_none());
        assert_eq!(hub.queue_snapshot().total_runs, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_queue_requires_new_inbound_inventory_for_exact_target() {
        use aoqi_protocol::QueueStopCondition;
        let dir = temp_test_dir("queue_live_inventory");
        let hub = AutomationHub::new(&dir, dir.join("replays"), Logger::in_memory());
        let mut stage = QueueStage::new("获取物品", GrindAction::Run, "test");
        stage.stop_condition = QueueStopCondition::OnDropItem;
        stage.condition_expr = "宝石".into();
        let cfg = QueueConfig { stages: vec![stage], ..Default::default() };
        let mut summary = analyze_battle_json(EMBEDDED_BATTLE_FIXTURE).unwrap();
        let inv = |qty| make_xt("UserExtension","2_1_10",json!({"inventory":{"宝石":qty}}), 123);
        hub.start_queue(cfg.clone());
        assert!(hub.step_queue().is_none(), "must not send without a baseline");
        assert_eq!(hub.queue_snapshot().state, QueueRunState::Failed);
        hub.observe_packet(&inv(10));
        hub.resume_queue();
        hub.step_queue().unwrap();
        let mut outgoing = inv(11);
        outgoing.direction = PacketDirection::Outbound;
        hub.observe_packet(&outgoing);
        hub.observe_packet(&make_xt("UserExtension","2_1_10", json!({"inventory":{"超级宝石":10}}), 124));
        hub.settle_queue_battle(&summary);
        assert_eq!(hub.queue_snapshot().state, QueueRunState::Failed);
        assert!(hub.step_queue().is_none());
        hub.start_queue(cfg);
        hub.step_queue().unwrap();
        hub.observe_packet(&inv(10));
        hub.settle_queue_battle(&summary);
        assert_eq!(hub.queue_snapshot().state, QueueRunState::Running);
        hub.step_queue().unwrap();
        hub.observe_packet(&inv(11));
        summary.battle_id += 1;
        hub.settle_queue_battle(&summary);
        assert_eq!(hub.queue_snapshot().state, QueueRunState::Completed);
        assert_eq!(hub.queue_snapshot().total_runs, 2);
        assert!(hub.step_queue().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_conditions_and_duplicate_battles_fail_closed() {
        use aoqi_protocol::QueueStopCondition;
        let mut stage = QueueStage::new("队列", GrindAction::Run, "test");
        stage.stop_condition = QueueStopCondition::TraitExpr;
        stage.condition_expr = "damage>100 && bad_type".into();
        let mut q = QueueScheduler::in_memory();
        q.start(QueueConfig { stages: vec![stage.clone()], ..Default::default() });
        assert!(q.step().is_none());
        assert_eq!(q.snapshot().state, QueueRunState::Failed);
        stage.condition_expr = "rounds>=8".into();
        stage.repeat = 2;
        q.start(QueueConfig { stages: vec![stage.clone()], ..Default::default() });
        let summary = analyze_battle_json(EMBEDDED_BATTLE_FIXTURE).unwrap();
        for _ in 0..2 {
            q.step().unwrap();
            q.settle_with_inventory(&summary, |_| None);
        }
        assert_eq!(q.snapshot().state, QueueRunState::Failed);
        assert_eq!(q.snapshot().total_runs, 1);
        stage.repeat = 1;
        q.start(QueueConfig { stages: vec![stage], ..Default::default() });
        q.step().unwrap();
        q.settle_with_inventory(&summary, |_| None);
        assert_eq!(q.snapshot().state, QueueRunState::Failed);
        assert!(q.step().is_none());
        q.resume();
        assert_eq!(q.snapshot().state, QueueRunState::Failed, "resume cannot bypass cap");
    }

    #[test]
    fn selected_stage_is_isolated_and_pausing_preserves_the_pending_settlement() {
        let mut cfg = QueueConfig::default();
        let mut selected = QueueStage::new("只运行这关", GrindAction::Run, "B");
        selected.enabled = false;
        selected.repeat = 2;
        cfg.stages.push(selected);
        let single = cfg.single_stage(1).unwrap();
        assert!(cfg.single_stage(2).is_none());
        assert_eq!(single.stages.len(), 1);
        assert!(!cfg.stages[1].enabled);
        let mut q = QueueScheduler::in_memory();
        q.start(single);
        assert_eq!(q.step().unwrap().target_code, "B");
        q.pause();
        q.resume();
        assert!(q.step().is_none(), "must not resend a pending challenge");
        q.pause();
        q.settle_with_inventory(&analyze_battle_json(EMBEDDED_BATTLE_FIXTURE).unwrap(), |_| None);
        assert_eq!(q.snapshot().state, QueueRunState::Paused);
        assert_eq!(q.snapshot().total_runs, 1);
        q.resume();
        assert_eq!(q.step().unwrap().repeat_index, 1);
    }

    #[test]
    fn queue_scheduler_runs_stages_respects_stop_on_win_headless_and_triggers() {
        let mut s1 = QueueStage::new("准备阵容", GrindAction::Prepare, "prep_boss");
        s1.repeat = 1;
        let mut s2 = QueueStage::new("首胜即停", GrindAction::Run, "boss_stage");
        s2.repeat = 5;
        s2.stop_on_win = true;
        let mut s3 = QueueStage::new("禁用阶段", GrindAction::Suicide, "skip_me");
        s3.enabled = false;
        let mut s4 = QueueStage::new("返回大厅", GrindAction::Return, "lobby");
        s4.repeat = 1;

        let cfg = QueueConfig {
            stages: vec![s1, s2, s3, s4],
            headless: true,
            notify: true,
            speak: true,
            warned: false,
            ..QueueConfig::default()
        };

        let mut sched = QueueScheduler::in_memory();
        sched.start(cfg);
        assert!(sched.should_request_headless());
        assert!(!sched.should_notify());
        assert!(!sched.should_speak());

        // Stage 0: Prepare (1 repeat)
        let d0 = sched.step().unwrap();
        assert_eq!(d0.stage_index, 0);
        assert_eq!(d0.action, GrindAction::Prepare);
        assert!(d0.request_headless);
        sched.on_battle_result(false);

        // Stage 1: Run with stop_on_win=true -> lose once, then win once -> advances!
        let d1 = sched.step().unwrap();
        assert_eq!(d1.stage_index, 1);
        assert_eq!(d1.repeat_index, 0);
        sched.on_battle_result(false);

        let d2 = sched.step().unwrap();
        assert_eq!(d2.stage_index, 1);
        assert_eq!(d2.repeat_index, 1);
        sched.on_battle_result(true);

        // Stage 2 is disabled, so next directive must jump straight to Stage 3 (Return)!
        let d3 = sched.step().unwrap();
        assert_eq!(d3.stage_index, 3);
        assert_eq!(d3.action, GrindAction::Return);
        sched.on_battle_result(true);

        let snap = sched.snapshot();
        assert_eq!(snap.state, QueueRunState::Completed);
        assert_eq!(snap.total_runs, 4);
        assert_eq!(snap.total_wins, 2);
        assert!(!sched.should_request_headless());
        assert!(sched.should_notify());
        assert!(sched.should_speak());
        assert!(sched.step().is_none());
    }

    #[test]
    fn queue_scheduler_failure_backoff_pauses_on_max_failures_and_can_resume() {
        let mut stage = QueueStage::new("高难关卡", GrindAction::Preset, "hard_mode");
        stage.repeat = 3;
        stage.max_failures = 3;
        stage.cooldown_ms = 500;

        let cfg = QueueConfig {
            stages: vec![stage],
            headless: true,
            notify: true,
            speak: false,
            warned: false,
            ..QueueConfig::default()
        };

        let mut sched = QueueScheduler::in_memory();
        sched.start(cfg);

        // Failure 1 -> cooldown doubles from 500 to 1000
        let d1 = sched.step().unwrap();
        assert_eq!(d1.cooldown_ms, 500);
        sched.on_step_failed("disconnect 1");

        // Failure 2 -> cooldown doubles to 2000
        let d2 = sched.step().unwrap();
        assert_eq!(d2.cooldown_ms, 1000);
        sched.on_step_failed("disconnect 2");

        // Failure 3 -> reaches max_failures=3 -> Failed (anomaly pause!)
        let d3 = sched.step().unwrap();
        assert_eq!(d3.cooldown_ms, 2000);
        sched.on_step_failed("disconnect 3");

        assert_eq!(sched.snapshot().state, QueueRunState::Failed);
        assert!(!sched.should_request_headless());
        assert!(sched.should_notify());
        assert!(sched.step().is_none());

        // Manual resume resets consecutive_failures and continues!
        sched.resume();
        assert_eq!(sched.snapshot().state, QueueRunState::Running);
        assert_eq!(sched.snapshot().consecutive_failures, 0);
        let d4 = sched.step().unwrap();
        assert_eq!(d4.cooldown_ms, 500);
    }

    #[test]
    fn queue_scheduler_crash_checkpoint_saves_and_recovers_exact_progress() {
        let dir = temp_test_dir("queue_checkpoint");
        let ckpt_path = dir.join(QUEUE_CHECKPOINT_FILE_NAME);

        let mut s0 = QueueStage::new("阶段一", GrindAction::Run, "stage_one");
        s0.repeat = 2;
        let mut s1 = QueueStage::new("阶段二", GrindAction::Preset, "stage_two");
        s1.repeat = 5;

        let cfg = QueueConfig {
            stages: vec![s0, s1],
            headless: true,
            notify: true,
            speak: false,
            warned: false,
            ..QueueConfig::default()
        };

        {
            let mut sched = QueueScheduler::in_data_dir(&dir);
            sched.start(cfg);
            // Complete stage 0 (2 repeats)
            sched.step().unwrap();
            sched.on_battle_result(true);
            sched.step().unwrap();
            sched.on_battle_result(false);
            // Complete 2 of 5 repeats in stage 1, then simulate crash while step 3 is in flight!
            sched.step().unwrap();
            sched.on_battle_result(true);
            sched.step().unwrap();
            sched.on_battle_result(true);
            sched.step().unwrap();
            assert!(ckpt_path.exists(), "checkpoint must be persisted atomically");
        } // Simulated process crash (drop without cancel/complete)

        // Recover after restart!
        let mut recovered =
            QueueScheduler::recover_from_checkpoint(&ckpt_path).expect("recover checkpoint");
        let snap = recovered.snapshot();
        assert!(snap.recovered_from_checkpoint);
        assert_eq!(snap.state, QueueRunState::Running);
        assert_eq!(snap.current_stage_index, 1);
        assert_eq!(snap.current_repeat, 2);
        assert_eq!(snap.target_repeat, 5);
        assert_eq!(recovered.remaining_repeats_in_stage(), 3);
        assert_eq!(snap.total_runs, 4);
        assert_eq!(snap.total_wins, 3);

        // Finish remaining 3 repeats cleanly; checkpoint file should be removed upon completion.
        for expected_repeat in 2..5 {
            let dir_step = recovered.step().expect("continue recovered repeat");
            assert_eq!(dir_step.stage_index, 1);
            assert_eq!(dir_step.repeat_index, expected_repeat);
            recovered.on_battle_result(true);
        }
        assert_eq!(recovered.snapshot().state, QueueRunState::Completed);
        assert!(!ckpt_path.exists(), "checkpoint cleared after clean completion");

        let _ = fs::remove_dir_all(&dir);
    }

    // -------------------------------------------------------------------------
    // 5. WorldStateStore Tests
    // -------------------------------------------------------------------------

    #[test]
    fn world_state_store_tracks_tasks_daily_points_mails_arena_battle_and_materials() {
        let mut world = WorldStateStore::new();

        // 1. TaskExtension 6_0 (full list) and 6_4 (single update)
        let pkt_tasks = make_xt(
            "TaskExtension",
            "6_0",
            json!({
                "tasks": [
                    {"id": "101", "taskId": 101, "state": 1, "curStepId": 1},
                    {"id": "102", "taskId": 102, "state": 0, "curStepId": 0}
                ]
            }),
            1000,
        );
        assert_eq!(world.observe_packet(&pkt_tasks), WorldUpdateKind::Tasks);
        assert_eq!(world.snapshot().tasks.len(), 2);

        let pkt_task_upd = make_xt(
            "TaskExtension",
            "6_4",
            json!({"id": "101", "taskId": 101, "state": 2, "curStepId": 3}),
            1100,
        );
        assert_eq!(world.observe_packet(&pkt_task_upd), WorldUpdateKind::Tasks);
        assert_eq!(world.snapshot().tasks[0].state, Some(2));
        assert_eq!(world.snapshot().tasks[0].cur_step_id, Some(3));

        // 2. TimelinessActExtension dt_0 & dt_3 active points
        let pkt_daily = make_xt(
            "TimelinessActExtension",
            "1008_20170623_dt_3",
            json!({"activePoints": 120}),
            1200,
        );
        assert_eq!(world.observe_packet(&pkt_daily), WorldUpdateKind::DailyActive);
        assert_eq!(world.snapshot().active_daily_points, Some(120));

        // 3. MailBoxExtension 62_2 list + 62_A incoming + 62_5 claim
        let pkt_mails = make_xt(
            "MailBoxExtension",
            "62_2",
            json!({
                "mails": [
                    {"mailId": "m1", "title": "周常奖励", "sender": "系统", "hasAttachment": true, "claimed": false, "read": false}
                ]
            }),
            1300,
        );
        assert_eq!(world.observe_packet(&pkt_mails), WorldUpdateKind::Mails);
        assert_eq!(world.snapshot().mails.len(), 1);

        let pkt_new_mail = make_xt(
            "MailBoxExtension",
            "62_A",
            json!({"mailId": "m2", "title": "竞技场结算", "sender": "竞技场", "hasAttachment": true}),
            1400,
        );
        assert_eq!(world.observe_packet(&pkt_new_mail), WorldUpdateKind::Mails);
        assert_eq!(world.snapshot().mails.len(), 2);

        let pkt_claim = make_xt("MailBoxExtension", "62_5", json!({"mailId": "m1"}), 1500);
        assert_eq!(world.observe_packet(&pkt_claim), WorldUpdateKind::Mails);
        assert!(world.snapshot().mails[0].claimed);

        // 4. ArenaExtension 16_24_A
        let pkt_arena = make_xt(
            "ArenaExtension",
            "16_24_A",
            json!({"rank": 42, "score": 2150, "leftCount": 4, "wins": 18, "season": 9}),
            1600,
        );
        assert_eq!(world.observe_packet(&pkt_arena), WorldUpdateKind::Arena);
        let arena = world.arena_info().expect("arena info");
        assert_eq!(arena.rank, Some(42));
        assert_eq!(arena.score, Some(2150));
        assert_eq!(arena.remaining_chances, Some(4));
        assert_eq!(world.snapshot().materials.get("arena_rank"), Some(&42));

        // 5. Player & inventory materials
        let pkt_inv = make_xt(
            "GenericExtension",
            "bag_sync",
            json!({
                "duoduoId": "21703013",
                "nickname": "开心飞蛾",
                "coins": 888888,
                "diamonds": 320,
                "materials": {"gold_orb": 15, "exp_fruit": 240}
            }),
            1700,
        );
        assert_eq!(
            world.observe_packet(&pkt_inv),
            WorldUpdateKind::InventoryOrPlayer
        );
        let snap = world.snapshot();
        assert!(snap.player.logged_in);
        assert_eq!(snap.player.nickname.as_deref(), Some("开心飞蛾"));
        assert_eq!(snap.player.coins, Some(888_888));
        assert_eq!(snap.materials.get("gold_orb"), Some(&15));

        // 6. BattleExtension 1019_1_0
        let battle_val: serde_json::Value =
            serde_json::from_str(EMBEDDED_BATTLE_FIXTURE).unwrap();
        let pkt_battle = make_xt("BattleExtension", "1019_1_0", battle_val, 1800);
        assert_eq!(world.observe_packet(&pkt_battle), WorldUpdateKind::Battle);
        assert_eq!(
            world.snapshot().last_battle.as_ref().unwrap().battle_id,
            9_988_776_655
        );
        assert_eq!(world.packets_observed(), 9);
    }

    // -------------------------------------------------------------------------
    // 6. AutomationHub Priority Queue, Integration & Thread-Safety Tests
    // -------------------------------------------------------------------------

    #[test]
    fn automation_hub_priority_queue_orders_high_before_normal_and_logs_results() {
        let dir = temp_test_dir("hub_priority");
        let paths = RuntimePaths::from_root(&dir);
        let hub = AutomationHub::from_runtime_paths(&paths, Logger::in_memory());
        hub.set_connection_state(true, true, true, true);

        let mk = |id: &str, prio: CommandPriority| AutomationCommand {
            id: id.to_owned(),
            kind: "test".to_owned(),
            label: id.to_owned(),
            args: json!({}),
            priority: prio,
        };

        hub.submit(mk("normal-1", CommandPriority::Normal));
        hub.submit(mk("normal-2", CommandPriority::Normal));
        hub.submit(mk("high-1", CommandPriority::High));
        hub.submit(mk("high-2", CommandPriority::High));
        assert_eq!(hub.status_snapshot().queued, 4);

        let c1 = hub.pop_next().unwrap();
        assert_eq!(c1.id, "high-1");
        assert!(hub.status_snapshot().busy);
        hub.record_result(&c1.label, true, "done 1");

        let c2 = hub.pop_next().unwrap();
        assert_eq!(c2.id, "high-2");
        hub.record_result(&c2.label, false, "err 2");

        let c3 = hub.pop_next().unwrap();
        assert_eq!(c3.id, "normal-1");
        hub.record_result(&c3.label, true, "done 3");

        // Cancel remaining queued command ("normal-2").
        assert_eq!(hub.cancel_queued(), 1);
        assert!(hub.pop_next().is_none());

        let st = hub.status_snapshot();
        assert!(st.connected && st.bridge_ready && st.socket_connected && st.services_ready);
        assert!(!st.busy);
        assert_eq!(st.queued, 0);
        assert_eq!(st.completed, 2);
        assert_eq!(st.failed, 1);
        assert_eq!(st.recent.len(), 3);
        assert_eq!(st.last_command, "normal-1");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn automation_hub_auto_saves_matched_battle_replay_and_is_thread_safe() {
        let dir = temp_test_dir("hub_autosave");
        let paths = RuntimePaths::from_root(&dir);
        let hub = AutomationHub::from_runtime_paths(&paths, Logger::in_memory());

        hub.set_strategy(
            StrategyConfig {
                last_type: Some("activity:4807".to_owned()),
                last_name: "自动保存策略".to_owned(),
                sort: 0,
                exclusions: vec![],
                auto_save_matched_replays: true,
            },
            StrategyCriteria {
                win_only: true,
                activity_ids: vec![4807],
                min_rounds: Some(1),
                min_damage_a: Some(100_000),
            },
        );

        let mut battle_val: serde_json::Value =
            serde_json::from_str(EMBEDDED_BATTLE_FIXTURE).unwrap();
        battle_val["br"]["win"] = json!(0);
        battle_val["br"]["or"] = json!({"team": [
            {"id":0, "players":[{"cts":[{"id":2523}]}]},
            {"id":1, "players":[{"cts":[{"id":100001}]}]}
        ]});
        let turns = &mut battle_val["br"]["fr"][0]["rl"];
        turns[1]["cn"] = json!({"ahp": 0});
        turns[1]["trl"][0]["tti"] = json!(0);
        turns[1]["trl"][0]["tn"]["ahp"] = json!(123);
        let pkt = make_xt("BattleExtension", "1019_1_0", battle_val, 2000);
        assert_eq!(hub.observe_packet(&pkt), WorldUpdateKind::Battle);

        let saved = hub.list_replays().expect("list auto-saved replays");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].battle_id, Some(9_988_776_655));

        // Verify Send + Sync concurrent submissions across threads.
        let mut handles = Vec::new();
        for t in 0..4 {
            let h = hub.clone();
            handles.push(thread::spawn(move || {
                for i in 0..5 {
                    h.submit(AutomationCommand {
                        id: format!("t{t}-{i}"),
                        kind: "ping".to_owned(),
                        label: format!("t{t}-{i}"),
                        args: json!({}),
                        priority: if i % 2 == 0 {
                            CommandPriority::High
                        } else {
                            CommandPriority::Normal
                        },
                    });
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread join");
        }
        assert_eq!(hub.status_snapshot().queued, 20);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_checkpoint_rejects_corrupt_or_wrong_version_and_cancel_clears_file() {
        let dir = temp_test_dir("ckpt_corrupt");
        let bad_path = dir.join("bad_ckpt.json");
        fs::write(&bad_path, "{broken json").unwrap();
        assert!(matches!(
            QueueScheduler::recover_from_checkpoint(&bad_path),
            Err(AutomationError::CheckpointCorrupt(_))
        ));

        let wrong_ver = dir.join("wrong_ver.json");
        fs::write(
            &wrong_ver,
            json!({
                "version": 99,
                "config": QueueConfig::default(),
                "state": "running",
                "current_stage_index": 0,
                "current_repeat": 0,
                "total_runs": 0,
                "total_wins": 0,
                "consecutive_failures": 0,
                "saved_at_ms": 0,
                "last_message": ""
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(
            QueueScheduler::recover_from_checkpoint(&wrong_ver),
            Err(AutomationError::CheckpointCorrupt(_))
        ));

        // Cancelling removes checkpoint cleanly.
        let mut sched = QueueScheduler::in_data_dir(&dir);
        sched.start(QueueConfig::default());
        assert!(dir.join(QUEUE_CHECKPOINT_FILE_NAME).exists());
        sched.cancel();
        assert!(!dir.join(QUEUE_CHECKPOINT_FILE_NAME).exists());
        assert_eq!(sched.snapshot().state, QueueRunState::Cancelled);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn world_state_store_consumes_parsed_smartfox_percent_xt_frames() {
        let mut world = WorldStateStore::new();

        let p1 = aoqi_protocol::parse_xt_frame(
            r#"%xt%TaskExtension%6_0%1%{"tasks":[{"id":"t1","taskId":9001,"state":1,"curStepId":2}]}%"#,
            PacketDirection::Inbound,
            3000,
        )
        .expect("parse task xt");
        assert_eq!(world.observe_packet(&p1), WorldUpdateKind::Tasks);
        assert_eq!(world.snapshot().tasks.len(), 1);
        assert_eq!(world.snapshot().tasks[0].task_id, Some(9001));

        let p2 = aoqi_protocol::parse_xt_frame(
            r#"%xt%TimelinessActExtension%1008_20170623_dt_0%1%{"active":95}%"#,
            PacketDirection::Inbound,
            3100,
        )
        .expect("parse daily active xt");
        assert_eq!(world.observe_packet(&p2), WorldUpdateKind::DailyActive);
        assert_eq!(world.snapshot().active_daily_points, Some(95));

        let p3 = aoqi_protocol::parse_xt_frame(
            r#"%xt%ArenaExtension%16_24_A%1%{"rank":7,"score":3100,"chances":3}%"#,
            PacketDirection::Inbound,
            3200,
        )
        .expect("parse arena xt");
        assert_eq!(world.observe_packet(&p3), WorldUpdateKind::Arena);
        assert_eq!(world.arena_info().unwrap().rank, Some(7));
        assert_eq!(world.snapshot().materials.get("arena_score"), Some(&3100));
    }

    #[test]
    fn live_daily_only_autoruns_selected_sign_after_sync_once_and_never_retries_writes() {
        let dir = temp_test_dir("login_daily");
        let hub = AutomationHub::from_runtime_paths(&RuntimePaths::from_root(&dir), Logger::in_memory());
        let preset = DailyPresetConfig {
            items: DailyItemId::ALL.to_vec(),
            auto_run_on_login: true,
            ..DailyPresetConfig::default()
        };
        let mut list = make_xt("TaskExtension", "6_0", json!({"tl":[{"tid":1,"s":1}]}), 100);
        assert!(hub.start_live_daily(preset.clone()).is_err());
        hub.set_connection_state(true, true, true, true);
        assert!(!hub.auto_daily_on_login(&preset));
        list.direction = PacketDirection::Outbound;
        hub.observe_packet(&list);
        assert!(!hub.auto_daily_on_login(&preset));
        list.direction = PacketDirection::Inbound;
        hub.observe_packet(&list);
        assert!(hub.auto_daily_on_login(&preset));
        assert_eq!(hub.daily_snapshot().total, 1);
        assert_eq!(hub.next_daily_action().unwrap().0, DailyItemId::Sign);
        assert_eq!(hub.arm_daily_reply(), Some(5_000));
        let mut query = make_xt("LeagueExtension", "1015_1_1", json!({"ihs":false}), 1);
        hub.observe_packet(&query);
        assert!(hub.next_daily_action().is_none(), "stale reply must not wake the job");
        query.timestamp_ms = aoqi_telemetry::unix_millis();
        hub.observe_packet(&query);
        assert!(matches!(hub.next_daily_action(), Some((_, DailyStepAction::InvokeBridge { ref command, .. })) if command == "league_sign_once"));
        assert_eq!(hub.arm_daily_reply(), Some(5_000));
        hub.observe_packet(&make_xt("LeagueExtension", "1015_1_2",
            json!({"ok":true, "error":"denied"}), aoqi_telemetry::unix_millis()));
        assert_eq!(hub.daily_snapshot().failed, 1);
        assert!(hub.next_daily_action().is_none());
        hub.set_connection_state(false, false, false, false);
        hub.set_connection_state(true, true, true, true);
        hub.observe_packet(&list);
        assert!(!hub.auto_daily_on_login(&preset));
        let mut invalid = preset.clone();
        invalid.count = u32::MAX;
        assert!(hub.start_live_daily(invalid).is_err());
        hub.start_live_daily(preset).unwrap();
        hub.next_daily_action().unwrap();
        hub.arm_daily_reply().unwrap();
        hub.fail_live_daily("timeout");
        assert_eq!(hub.daily_snapshot().failed, 1);
        assert!(!hub.daily_snapshot().active);
        assert!(hub.next_daily_action().is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hunt_once_requires_a_fresh_matching_reply_and_does_not_retry() {
        let preset = DailyPresetConfig {
            items: vec![DailyItemId::Hunt, DailyItemId::Hunt],
            count: 99,
            ..Default::default()
        };
        let mut engine = DailyEngine::new();
        engine.start(preset.clone());
        assert_eq!(engine.snapshot().total, 1);
        assert!(matches!(engine.next_action(),
            Some((DailyItemId::Hunt, DailyStepAction::InvokeBridge {command, args}))
                if command == "hunt_once" && args == json!({})));
        let mut reply = make_xt("UserExtension", "2_4_B",
            json!({"sgms": 0, "pisa": [12], "pisan": [1]}), 2000);
        assert!(!engine.on_packet(&reply));
        assert_eq!(engine.arm_reply(2000), Some(6000));
        assert_eq!(engine.arm_reply(2000), None);
        for (ext, cmd, stamp) in [
            ("UserExtension", "2_4_B", 1999),
            ("UserExtension", "2_4_B", 8000),
            ("PJXExtension", "2_4_B", 2001),
            ("UserExtension", "2_4_N", 2001),
            ("UserExtension", "2_4_T", 2001),
        ] {
            assert!(!engine.on_packet(&make_xt(ext, cmd, reply.params.clone(), stamp)));
        }
        reply.direction = PacketDirection::Outbound;
        assert!(!engine.on_packet(&reply));
        reply.direction = PacketDirection::Inbound;
        assert!(engine.on_packet(&reply));
        assert!(!engine.on_packet(&reply));
        assert_eq!(engine.snapshot().completed, 1);
        assert!(engine.next_action().is_none());

        for rejected in [json!({"sgms": 1, "exp": 1, "$": 5}), json!({"ok": false})] {
            engine.start(preset.clone());
            engine.next_action().unwrap();
            engine.arm_reply(2000).unwrap();
            assert!(engine.on_packet(&make_xt("UserExtension", "2_4_B", rejected, 2001)));
            assert_eq!(engine.snapshot().failed, 1);
            assert!(engine.next_action().is_none());
        }
        engine.start(preset);
        engine.next_action().unwrap();
        engine.on_action_result(false, "点击失败".into());
        assert_eq!(engine.snapshot().failed, 1);
        assert!(engine.next_action().is_none());
    }

    #[test]
    fn hunt_requires_mask_and_exp_or_a_drop_without_rejection() {
        for obj in [
            json!({"sgms": 1, "exp": 10}),
            json!({"sgms": 0, "pisa": [1], "pisan": [1]}),
            json!({"sgms": 4, "pisa": "12", "pisan": 1}),
        ] {
            assert!(hunt_confirmed(obj.as_object().unwrap()));
        }
        for obj in [
            json!({"ok": true}), json!({"sgms": 1}), json!({"exp": 1}),
            json!({"sgms": "1", "exp": 1}), json!({"sgms": 1, "exp": 0}),
            json!({"sgms": 1, "exp": 1, "ok": false}),
            json!({"sgms": 1, "exp": 1, "$": null}),
            json!({"sgms": 1, "exp": 1, "data": {"$": "error"}}),
            json!({"sgms": 1, "pisa": 12, "pisan": []}),
            json!({"sgms": 1, "pisa": "   ", "pisan": 1}),
            json!({"sgms": 1, "pisa": [1]}),
        ] {
            assert!(!hunt_confirmed(obj.as_object().unwrap()));
        }
    }

    #[test]
    fn all_daily_requests_have_response_barriers() {
        for item in DailyItemId::ALL {
            let steps = build_actions_for_item(item, &DailyPresetConfig::default());
            for (index, action) in steps.iter().enumerate() {
                let ext = match action {
                    DailyStepAction::SendXt { ext, .. } => ext.as_str(),
                    DailyStepAction::InvokeBridge { command, .. } => match command.as_str() {
                        "hunt_once" => "UserExtension",
                        "league_sign_once" => "LeagueExtension",
                        _ => panic!("unexpected bridge {command}"),
                    },
                    _ => continue,
                };
                let Some(DailyStepAction::WaitEvent { expected_cmd, .. }) = steps.get(index + 1) else {
                    panic!("{item:?} {index} request lacks reply barrier");
                };
                assert_eq!(aoqi_protocol::infer_extension_from_cmd(expected_cmd), ext,
                    "direct reply for {item:?} {expected_cmd} must reach the correct extension");
            }
        }
    }

    #[test]
    fn story_and_daily_wait_for_grind_and_are_not_restarted_by_refresh() {
        let dir = temp_test_dir("daily_mutual_exclusion");
        let hub = AutomationHub::from_runtime_paths(&RuntimePaths::from_root(&dir), Logger::in_memory());
        let preset = DailyPresetConfig { auto_run_on_login: true, ..Default::default() };
        hub.set_connection_state(true, true, true, true);
        let list = make_xt("TaskExtension", "6_0", json!({"tl":[{"tid":1, "s":1}]}), 100);
        hub.observe_packet(&list);
        hub.start_queue(aoqi_protocol::QueueConfig::default());
        assert!(!hub.auto_daily_on_login(&preset));
        for paused in [false, true] {
            if paused {
                hub.pause_queue();
            }
            assert!(hub.start_live_daily(preset.clone()).is_err());
            assert!(hub.start_story(vec![1]).is_err());
        }
        hub.cancel_queue();
        hub.observe_packet(&list);
        assert!(!hub.auto_daily_on_login(&preset));
        assert!(hub.start_live_daily(preset).is_ok());
        assert!(hub.start_story(vec![1]).is_err());
        hub.cancel_daily();
        assert!(hub.start_story(vec![1]).is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn league_sign_checks_status_before_and_after_the_native_button() {
        let mut engine = DailyEngine::new();
        let preset = DailyPresetConfig { items: vec![DailyItemId::Sign], ..Default::default() };
        for already_signed in [true, false] {
            engine.start(preset.clone());
            assert!(matches!(engine.next_action(), Some((_, DailyStepAction::SendXt {cmd, ..})) if cmd == "1015_1_1"));
            engine.arm_reply(100).unwrap();
            for incomplete in [json!({}), json!({"ok":true}), json!({"ihs":null}), json!({"ihs":2})] {
                assert!(!engine.on_packet(&make_xt("LeagueExtension", "1015_1_1", incomplete, 101)));
            }
            assert!(engine.on_packet(&make_xt("LeagueExtension", "1015_1_1", json!({"ihs":already_signed}), 102)));
            if already_signed {
                assert_eq!(engine.snapshot().completed, 1);
                assert!(engine.next_action().is_none());
                continue;
            }
            assert!(matches!(engine.next_action(), Some((_, DailyStepAction::InvokeBridge {command, ..})) if command == "league_sign_once"));
            let timeout = engine.arm_reply(110).unwrap();
            assert!(!engine.on_packet(&make_xt("LeagueExtension", "1015_1_2", json!({"sv":["a"]}), 110+timeout)));
            assert!(!engine.on_packet(&make_xt("LeagueExtension", "1015_1_2", json!({"ok":true}), 111)));
            assert!(engine.on_packet(&make_xt("LeagueExtension", "1015_1_2", json!({"sv":["a"]}), 112)));
            assert!(matches!(engine.next_action(), Some((_, DailyStepAction::SendXt {cmd, ..})) if cmd == "1015_1_1"));
            engine.arm_reply(120).unwrap();
            assert!(engine.on_packet(&make_xt("LeagueExtension", "1015_1_1", json!({"ihs":false}), 121)));
            assert!(!engine.snapshot().active);
            assert_eq!(engine.snapshot().failed, 1);
            assert!(engine.next_action().is_none());
        }
    }

    #[test]
    fn live_story_ack_is_not_a_task_update_and_disconnect_stops_the_batch() {
        let dir = temp_test_dir("story_live");
        let hub = AutomationHub::from_runtime_paths(&RuntimePaths::from_root(&dir), Logger::in_memory());
        hub.set_connection_state(true, true, true, true);
        let before_sync = hub.start_story(vec![1, 2]);
        assert!(before_sync.is_err());
        let list = make_xt("TaskExtension", "6_0", json!({"tl":[{"tid":1,"s":1,"t":1},{"tid":2,"s":0}]}), 100);
        hub.observe_packet(&list);
        hub.start_story(vec![1, 2]).unwrap();
        assert_eq!(hub.next_story_step(std::time::Instant::now()), Some(1));
        hub.observe_packet(&make_xt("TaskExtension", "6_2", json!({"task_id":1,"ok":true}), aoqi_telemetry::unix_millis()));
        assert_eq!(hub.world_snapshot().tasks[0].cur_step_id, Some(1));
        assert_eq!(hub.status_snapshot().story.confirmed, 0);
        hub.observe_packet(&make_xt("TaskExtension", "6_4", json!({"tid":1,"s":1,"t":2}), aoqi_telemetry::unix_millis()));
        assert_eq!(hub.status_snapshot().story.confirmed, 1);
        assert!(hub.start_live_daily(DailyPresetConfig::default()).is_err());
        hub.set_connection_state(false, false, false, false);
        assert!(hub.next_story_step(std::time::Instant::now()).is_none());
        assert!(!hub.status_snapshot().story.active);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn automation_hub_coordinates_daily_packets_formations_and_queue_recovery() {
        let dir = temp_test_dir("hub_end_to_end");
        let paths = RuntimePaths::from_root(&dir);

        {
            let hub = AutomationHub::from_runtime_paths(&paths, Logger::in_memory());

            // 1. Start daily with Sign and drive WaitEvent through Hub::observe_packet.
            let mut preset = DailyPresetConfig::default();
            preset.items = vec![DailyItemId::Sign];
            hub.start_daily(preset);

            let (item, act1) = hub.next_daily_action().expect("step 1");
            assert_eq!(item, DailyItemId::Sign);
            assert!(matches!(
                act1,
                DailyStepAction::SendXt { ref ext, ref cmd, .. }
                    if ext == "LeagueExtension" && cmd == "1015_1_1"
            ));
            hub.on_daily_action_result(true, "sent query");

            let (_, act2) = hub.next_daily_action().expect("step 2 wait");
            assert!(matches!(act2, DailyStepAction::WaitEvent { .. }));
            let pkt = make_xt(
                "LeagueExtension",
                "1015_1_1",
                json!({"ihs": false}),
                4000,
            );
            let _ = hub.observe_packet(&pkt);
            assert_eq!(hub.daily_snapshot().items[0].done_steps, 2);

            let pkt_sign = make_xt(
                "SignInExtension",
                "39_0",
                json!({"signed": false, "signDays": 7, "active": 100}),
                4100,
            );
            assert_eq!(hub.observe_packet(&pkt_sign), WorldUpdateKind::DailyActive);
            assert_eq!(hub.world_snapshot().active_daily_points, Some(100));
            assert_eq!(hub.sign_in_info().and_then(|s| s.sign_days), Some(7));

            // 2. Persist a formation through Hub.
            hub.add_formation(FormationSpec {
                name: "挂机速刷队".to_owned(),
                tag: "grind".to_owned(),
                slots: vec![],
                notes: "auto".to_owned(),
            })
            .expect("add formation");

            // 3. Start queue, run 1 repeat, then simulate crash before finishing.
            let mut stage = QueueStage::new("活动副本", GrindAction::Run, "evt_1");
            stage.repeat = 4;
            hub.start_queue(QueueConfig {
                stages: vec![stage],
                headless: true,
                notify: true,
                speak: false,
                warned: false,
                ..QueueConfig::default()
            });
            assert!(hub.should_request_headless());
            hub.step_queue().unwrap();
            hub.on_queue_battle_result(true);
            hub.step_queue().unwrap();
        }

        // Fresh hub instance loads formations.json and recovers queue checkpoint!
        let hub2 = AutomationHub::from_runtime_paths(&paths, Logger::in_memory());
        assert_eq!(hub2.list_formations().len(), 1);
        assert_eq!(hub2.list_formations()[0].name, "挂机速刷队");

        assert!(hub2.recover_queue_checkpoint(None).expect("recover queue"));
        let status = hub2.status_snapshot();
        assert!(status.queue.recovered_from_checkpoint);
        assert_eq!(status.queue.current_stage_index, 0);
        assert_eq!(status.queue.current_repeat, 1);
        assert_eq!(status.queue.total_wins, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    // -------------------------------------------------------------------------
    // 7. Daily plan routing, bounded soak and heartbeat tests
    // -------------------------------------------------------------------------

    #[test]
    fn daily_plans_keep_expected_routes_and_hunt_uses_only_the_native_button() {
        let preset = DailyPresetConfig::default();
        let forbidden_exts = ["DailyFacadeExtension"];
        let forbidden_cmds = [
            "fossil_get",
            "fossil_sell",
            "treasure_claim",
            "farm_tree_harvest",
        ];

        assert_eq!(DailyItemId::ALL.len(), 19);
        assert_eq!(DailyItemId::GENERAL_ITEMS.len(), 10);
        assert_eq!(DailyItemId::ALLIANCE_ITEMS.len(), 9);

        let mut xt_by_item: std::collections::BTreeMap<&'static str, Vec<(String, String)>> =
            std::collections::BTreeMap::new();

        for item in DailyItemId::ALL {
            let actions = build_actions_for_item(item, &preset);
            if item == DailyItemId::Hunt {
                assert!(matches!(actions.as_slice(), [
                    DailyStepAction::InvokeBridge {command, ..},
                    DailyStepAction::WaitEvent {expected_cmd, ..}
                ] if command == "hunt_once" && expected_cmd == "2_4_B"));
                continue;
            }
            assert!(
                !actions.is_empty(),
                "daily item {:?} must emit at least one step",
                item
            );
            let mut pairs = Vec::new();
            for action in actions {
                if let DailyStepAction::SendXt { ext, cmd, .. } = action {
                    assert!(
                        !forbidden_exts.contains(&ext.as_str()),
                        "placeholder extension `{ext}` found in {:?}",
                        item
                    );
                    assert!(
                        !forbidden_cmds.contains(&cmd.as_str()),
                        "placeholder command `{cmd}` found in {:?}",
                        item
                    );
                    pairs.push((ext, cmd));
                }
            }
            assert!(
                !pairs.is_empty(),
                "daily item {:?} must emit SendXt actions",
                item
            );
            xt_by_item.insert(item.key(), pairs);
        }

        let has = |key: &str, ext: &str, cmd: &str| {
            xt_by_item
                .get(key)
                .map(|list| list.iter().any(|(e, c)| e == ext && c == cmd))
                .unwrap_or(false)
        };
        let has_ext = |key: &str, ext: &str| {
            xt_by_item
                .get(key)
                .map(|list| list.iter().any(|(e, _)| e == ext))
                .unwrap_or(false)
        };

        // Check the configured routes. This cannot establish server acceptance.
        assert!(has("sign", "LeagueExtension", "1015_1_1"));
        assert_eq!(xt_by_item["sign"].len(), 2);
        assert!(!has("sign", "LeagueExtension", "1015_2_M"));
        assert!(!has("sign", "SignInExtension", "39_0"));

        assert!(has("rewards", "TimelinessActExtension", "1008_20170623_dt_0"));
        assert!(has("rewards", "TimelinessActExtension", "1008_20170623_dt_1"));
        assert!(has("rewards", "TaskExtension", "6_0"));
        assert!(has("rewards", "MailBoxExtension", "62_1"));
        assert!(has("rewards", "MailBoxExtension", "62_5"));

        assert!(has("tree", "FarmExtension", "42_1"));
        assert!(has("tree", "FarmExtension", "42_1g"));

        assert!(!xt_by_item.contains_key("hunt"));

        assert!(has("fossilGet", "MaterialExtension", "3_4_0"));
        assert!(has("fossilGet", "MaterialExtension", "3_4_1"));

        assert!(has("fossilSell", "MaterialExtension", "3_4_0"));
        assert!(has("fossilSell", "MaterialExtension", "3_4_2"));

        assert!(has("starGift", "MaterialExtension", "3_11"));
        assert!(has_ext("starGift", "GiftBagExtension"));

        assert!(has("beast", "RideExtension", "129_0"));
        assert!(has("beast", "TaskExtension", "6_8"));

        assert!(has_ext("wheel", "LuckGodExtension"));
        assert!(has_ext("treasure", "TreasureExtension"));

        assert!(has("duel", "ArenaExtension", "16_24_A"));
        assert!(has("duel", "ArenaExtension", "16_24_V"));
        assert!(has("duel", "ArenaExtension", "16_24_K"));
        assert!(has("duel", "RobMedalArenaExtension", "60_1"));

        // Alliance 9 items
        assert!(has("lucky", "LeagueExtension", "1015_2A"));
        assert!(has("lucky", "GiftBoxExtension", "98_1"));
        assert!(has("lucky", "GiftBoxExtension", "98_2"));

        assert!(has("sweep", "LeagueExtension", "1015_2B"));
        assert!(has("sweep", "DailyTaskExtension", "67_1"));
        assert!(has("sweep", "DailyTaskExtension", "67_5"));

        assert!(has("diamonds", "LeagueExtension", "1015_5_2"));
        assert!(has("beans", "LeagueExtension", "1015_5_2"));
        assert!(has("withdraw", "LeagueExtension", "1015_5_3"));
        assert!(has("donate", "DonateExtension", "1015_5_1"));
        assert!(has("fruit", "DonateExtension", "1015_5_1"));
        assert!(has("assist", "LeagueTaskExtension", "1015_4A"));
    }

    #[test]
    fn daily_engine_accepts_only_matching_inbound_confirmations() {
        let mut engine = DailyEngine::new();
        let mut preset = DailyPresetConfig::default();
        preset.items = vec![DailyItemId::Sign];
        engine.start(preset);

        // Step 1: SendXt LeagueExtension/1015_1_1 -> progress message shows real ext/cmd
        let (_, act1) = engine.next_action().expect("step 1");
        assert!(matches!(act1, DailyStepAction::SendXt { .. }));
        let msg1 = &engine.snapshot().items[0].message;
        assert!(msg1.contains("LeagueExtension/1015_1_1"), "got: {msg1}");
        engine.on_action_result(true, "sent".to_owned());

        // Step 2: only the corresponding reply can advance the plan.
        let (_, act2) = engine.next_action().expect("step 2");
        assert!(matches!(
            act2,
            DailyStepAction::WaitEvent { ref expected_cmd, .. } if expected_cmd == "1015_1_1"
        ));
        // Non-matching packet must be ignored.
        let unrelated = make_xt("MailBoxExtension", "62_1", json!({}), 100);
        assert!(!engine.on_packet(&unrelated));

        let prefix_pkt = make_xt("LeagueExtension", "1015_1_1_ack", json!({"ok": true}), 110);
        assert!(!engine.on_packet(&prefix_pkt));
        let wrong = make_xt("OtherExtension", "1015_1_1", json!({"ok": true}), 110);
        assert!(!engine.on_packet(&wrong));
        let empty = make_xt("LeagueExtension", "1015_1_1", json!({}), 110);
        assert!(!engine.on_packet(&empty));
        let mut pkt = make_xt("LeagueExtension", "1015_1_1", json!({"ihs": 0}), 110);
        pkt.direction = PacketDirection::Outbound;
        assert!(!engine.on_packet(&pkt));
        pkt.direction = PacketDirection::Inbound;
        assert!(engine.on_packet(&pkt));
        let msg2 = &engine.snapshot().items[0].message;
        assert!(msg2.contains("LeagueExtension/1015_1_1"), "got: {msg2}");
        assert!(msg2.contains("精确匹配"), "got: {msg2}");

        assert!(matches!(engine.next_action(), Some((_, DailyStepAction::InvokeBridge {command, ..})) if command == "league_sign_once"));
        engine.arm_reply(119).unwrap();
        assert!(!engine.on_packet(&make_xt("LeagueExtension", "1015_2_M", json!({"ok":true}), 120)));
        assert!(engine.on_packet(&make_xt("LeagueExtension", "1015_1_2", json!({"sv":["a"]}), 120)));
        engine.next_action().unwrap();
        engine.arm_reply(121).unwrap();
        assert!(engine.on_packet(&make_xt("LeagueExtension", "1015_1_1", json!({"ihs":1}), 122)));
        assert_eq!(engine.snapshot().completed, 1);
        assert!(engine.next_action().is_none());
    }

    #[test]
    fn world_state_store_parses_signin_dailytask_mailbox_62_1_user_and_1019_fighting_reset() {
        let mut world = WorldStateStore::new();

        // 1. SignInExtension 39_0..39_5
        let pkt_sign_q = make_xt(
            "SignInExtension",
            "39_0",
            json!({"signed": false, "signDays": 12, "giftClaimed": false}),
            1000,
        );
        assert_eq!(world.observe_packet(&pkt_sign_q), WorldUpdateKind::DailyActive);
        assert_eq!(world.sign_in_info().and_then(|s| s.signed_today), Some(false));
        assert_eq!(world.sign_in_info().and_then(|s| s.sign_days), Some(12));

        let pkt_sign_do = make_xt("SignInExtension", "39_1", json!({"ret": 0, "signDays": 13}), 1100);
        assert_eq!(world.observe_packet(&pkt_sign_do), WorldUpdateKind::DailyActive);
        assert_eq!(world.sign_in_info().and_then(|s| s.signed_today), Some(true));
        assert_eq!(world.sign_in_info().and_then(|s| s.sign_days), Some(13));
        assert_eq!(world.snapshot().materials.get("sign_in_days"), Some(&13));

        let pkt_sign_bag = make_xt("SignInExtension", "39_2", json!({"ok": true}), 1150);
        assert_eq!(world.observe_packet(&pkt_sign_bag), WorldUpdateKind::DailyActive);
        assert_eq!(world.sign_in_info().and_then(|s| s.gift_claimed), Some(true));

        // 2. DailyTaskExtension 67_1..67_5
        let pkt_dt = make_xt(
            "DailyTaskExtension",
            "67_1",
            json!({
                "activePoints": 150,
                "finishedNum": 6,
                "sweepCount": 2,
                "dailyTasks": [{"id": "dt_1", "taskId": 6701, "state": 1, "curStepId": 1}]
            }),
            1200,
        );
        assert_eq!(world.observe_packet(&pkt_dt), WorldUpdateKind::DailyActive);
        assert_eq!(world.snapshot().active_daily_points, Some(150));
        assert_eq!(world.snapshot().tasks.len(), 1);
        assert_eq!(world.snapshot().materials.get("daily_task_finished"), Some(&6));
        assert_eq!(world.snapshot().materials.get("daily_task_sweep_left"), Some(&2));

        let pkt_dt_claim = make_xt("DailyTaskExtension", "67_5", json!({"ok": true}), 1250);
        assert_eq!(world.observe_packet(&pkt_dt_claim), WorldUpdateKind::DailyActive);
        assert_eq!(
            world.snapshot().materials.get("daily_task_reward_claimed"),
            Some(&1)
        );

        // 3. MailBoxExtension 62_1 unread notice + header, 62_4 read, 62_6 delete
        let pkt_mail_notice = make_xt(
            "MailBoxExtension",
            "62_1",
            json!({
                "unreadCount": 3,
                "headers": [
                    {"mailId": "hdr1", "title": "系统补偿", "sender": "GM", "hasAttachment": true}
                ]
            }),
            1300,
        );
        assert_eq!(world.observe_packet(&pkt_mail_notice), WorldUpdateKind::Mails);
        assert_eq!(world.snapshot().materials.get("mail_unread"), Some(&3));
        assert_eq!(world.snapshot().mails.len(), 1);

        let pkt_mail_read = make_xt("MailBoxExtension", "62_4", json!({"mailId": "hdr1"}), 1320);
        assert_eq!(world.observe_packet(&pkt_mail_read), WorldUpdateKind::Mails);
        assert!(world.snapshot().mails[0].read);

        let pkt_mail_del = make_xt("MailBoxExtension", "62_6", json!({"mailId": "hdr1"}), 1340);
        assert_eq!(world.observe_packet(&pkt_mail_del), WorldUpdateKind::Mails);
        assert!(world.snapshot().mails.is_empty());

        // 4. UserExtension coins/diamonds/energy/nickname/server + fighting=true
        let pkt_user = make_xt(
            "UserExtension",
            "userInfo",
            json!({
                "user": {
                    "name": "奥奇勇者",
                    "server": "双线一服",
                    "money": 1_234_567,
                    "zuanshi": 999,
                    "tili": 180,
                    "inBattle": true
                }
            }),
            1400,
        );
        assert_eq!(
            world.observe_packet(&pkt_user),
            WorldUpdateKind::InventoryOrPlayer
        );
        let p = world.snapshot().player;
        assert!(p.logged_in);
        assert_eq!(p.nickname.as_deref(), Some("奥奇勇者"));
        assert_eq!(p.server_name.as_deref(), Some("双线一服"));
        assert_eq!(p.coins, Some(1_234_567));
        assert_eq!(p.diamonds, Some(999));
        assert_eq!(p.energy, Some(180));
        assert!(p.fighting);

        // 5. Compact 1019_1_0 battle result clears fighting -> false
        let pkt_compact_battle = make_xt(
            "BattleExtension",
            "1019_1_0",
            json!({"_cmd": "1019_1_0", "bi": 777888, "ai": 4807, "win": 1}),
            1500,
        );
        assert_eq!(world.observe_packet(&pkt_compact_battle), WorldUpdateKind::Battle);
        assert!(!world.snapshot().player.fighting);
        let lb = world.snapshot().last_battle.expect("compact last_battle");
        assert_eq!(lb.battle_id, 777888);
        assert_eq!(lb.win_flag, Some(1));
    }

    #[test]
    fn world_state_store_enforces_strict_memory_caps_for_24h_soak() {
        let mut world = WorldStateStore::new();

        // Feed 900 distinct tasks via TaskExtension 6_4 -> must stay capped at MAX_WORLD_TASKS (512).
        for i in 0..900u64 {
            let pkt = make_xt(
                "TaskExtension",
                "6_4",
                json!({"id": format!("t_{i}"), "taskId": i, "state": 1, "curStepId": 1}),
                i,
            );
            world.observe_packet(&pkt);
        }
        assert_eq!(world.snapshot().tasks.len(), MAX_WORLD_TASKS);
        assert_eq!(world.snapshot().tasks.last().unwrap().id, "t_899");

        // Feed 900 distinct mails via MailBoxExtension 62_A -> must stay capped at MAX_WORLD_MAILS (512).
        for i in 0..900u64 {
            let pkt = make_xt(
                "MailBoxExtension",
                "62_A",
                json!({"mailId": format!("m_{i}"), "title": "通知", "sender": "系统"}),
                1000 + i,
            );
            world.observe_packet(&pkt);
        }
        assert_eq!(world.snapshot().mails.len(), MAX_WORLD_MAILS);
        assert_eq!(world.snapshot().mails.last().unwrap().mail_id, "m_899");

        // Feed 1,200 distinct material keys -> must stay capped at MAX_WORLD_MATERIALS (512).
        for i in 0..1_200u64 {
            let mut map = serde_json::Map::new();
            map.insert(format!("mat_{i:04}"), json!(i));
            let pkt = make_xt(
                "MaterialExtension",
                "3_4_1",
                json!({"materials": map}),
                2000 + i,
            );
            world.observe_packet(&pkt);
        }
        assert_eq!(world.snapshot().materials.len(), MAX_WORLD_MATERIALS);
        assert_eq!(world.snapshot().materials.get("mat_1199"), Some(&1199));
        assert!(!world.snapshot().materials.contains_key("mat_0000"));
    }

    #[test]
    fn queue_directive_resolve_xt_command_handles_explicit_slash_and_all_grind_actions() {
        let make_dir = |action: GrindAction, target: &str| QueueDirective {
            stage_index: 0,
            stage_id: "s1".to_owned(),
            stage_name: "测试阶段".to_owned(),
            action,
            target_code: target.to_owned(),
            repeat_index: 2,
            target_repeat: 5,
            formation_name: Some("破阵一队".to_owned()),
            cooldown_ms: 800,
            request_headless: true,
            recorded_ext: None,
            recorded_cmd: None,
            recorded_params: None,
        };

        // 1. Explicit "Ext/Cmd" splitting
        let (ext, cmd, params) =
            make_dir(GrindAction::Run, "ChallengeExtensionV2/1024_1").resolve_xt_command();
        assert_eq!(ext, "ChallengeExtensionV2");
        assert_eq!(cmd, "1024_1");
        assert_eq!(params["formation"], "破阵一队");
        assert_eq!(params["repeat"], 2);
        assert_eq!(params["headless"], true);

        let (ext2, cmd2, _) =
            make_dir(GrindAction::Run, "ArenaExtension/16_24_V").resolve_xt_command();
        assert_eq!(ext2, "ArenaExtension");
        assert_eq!(cmd2, "16_24_V");

        // 2. Fallback mapping for every GrindAction
        let (e_prep, c_prep, p_prep) =
            make_dir(GrindAction::Prepare, "boss_stage").resolve_xt_command();
        assert_eq!((e_prep.as_str(), c_prep.as_str()), ("ChallengeExtensionV2", "1024_0"));
        assert_eq!(p_prep["op"], "prepare");

        let (e_run, c_run, p_run) = make_dir(GrindAction::Run, "boss_stage").resolve_xt_command();
        assert_eq!((e_run.as_str(), c_run.as_str()), ("ChallengeExtensionV2", "1024_1"));
        assert_eq!(p_run["op"], "challenge");

        let (e_pre, c_pre, p_pre) =
            make_dir(GrindAction::Preset, "daily_preset").resolve_xt_command();
        assert_eq!((e_pre.as_str(), c_pre.as_str()), ("ChallengeExtensionV2", "1024_1"));
        assert_eq!(p_pre["preset"], true);

        let (e_sui, c_sui, p_sui) =
            make_dir(GrindAction::Suicide, "fast_lose").resolve_xt_command();
        assert_eq!((e_sui.as_str(), c_sui.as_str()), ("ChallengeExtensionV2", "1024_1"));
        assert_eq!(p_sui["fast_retreat"], true);

        let (e_rst, c_rst, p_rst) = make_dir(GrindAction::Reset, "stage_x").resolve_xt_command();
        assert_eq!((e_rst.as_str(), c_rst.as_str()), ("ChallengeExtensionV2", "1024_0"));
        assert_eq!(p_rst["op"], "reset");

        let (e_ret, c_ret, p_ret) = make_dir(GrindAction::Return, "lobby").resolve_xt_command();
        assert_eq!((e_ret.as_str(), c_ret.as_str()), ("PJXExtension", "2_0_1"));
        assert_eq!(p_ret["op"], "return_lobby");

        // Malformed slash target safely falls back to GrindAction mapping.
        let (e_bad, c_bad, _) = make_dir(GrindAction::Prepare, "BadOnly/").resolve_xt_command();
        assert_eq!((e_bad.as_str(), c_bad.as_str()), ("ChallengeExtensionV2", "1024_0"));
    }

    #[test]
    fn recovery_restore_and_formation_apply_xt_builders_produce_structured_payloads() {
        let (rec_ext, rec_cmd, rec_params) = build_auto_recovery_xt();
        assert_eq!(rec_ext, "PJXExtension");
        assert_eq!(rec_cmd, "2_1_18");
        assert!(rec_params.is_null());
        assert_eq!(AutomationHub::build_auto_recovery_xt(), (rec_ext, rec_cmd, rec_params));

        let (res_ext, res_cmd, res_params) = build_restore_xt();
        assert_eq!(res_ext, "UserExtension");
        assert_eq!(res_cmd, "restoreStatus");
        assert_eq!(res_params["sync_user"], true);
        assert_eq!(AutomationHub::build_restore_xt(), (res_ext, res_cmd, res_params));

        let spec = FormationSpec {
            name: "速刷boss阵".to_owned(),
            tag: "boss".to_owned(),
            slots: vec![
                FormationSlot {
                    slot_index: 3,
                    pet_id: 2582,
                    pet_name: "女帝".to_owned(),
                    power: 45_000,
                },
                FormationSlot {
                    slot_index: 0,
                    pet_id: 2523,
                    pet_name: "希望".to_owned(),
                    power: 42_000,
                },
            ],
            notes: "自动切阵".to_owned(),
        };

        let (f_ext, f_cmd, f_params) = build_formation_apply_xt(&spec);
        assert_eq!(f_ext, "PJXExtension");
        assert_eq!(f_cmd, "2_2_11");
        assert_eq!(f_params["name"], "速刷boss阵");
        assert_eq!(f_params["slot_count"], 2);
        assert_eq!(f_params["total_power"], 87_000);
        // Slots sorted by slot_index (0 then 3)
        assert_eq!(f_params["pet_ids"], json!([2523, 2582]));
        assert_eq!(f_params["slots"][0]["slot_index"], 0);
        assert_eq!(f_params["slots"][1]["slot_index"], 3);
        assert_eq!(AutomationHub::build_formation_apply_xt(&spec), (f_ext, f_cmd, f_params));

        // Verify hub.resolve_formation_apply_xt looks up saved formation cleanly.
        let dir = temp_test_dir("hub_formation_xt");
        let paths = RuntimePaths::from_root(&dir);
        let hub = AutomationHub::from_runtime_paths(&paths, Logger::in_memory());
        assert!(hub.resolve_formation_apply_xt("速刷boss阵").is_none());
        hub.add_formation(spec.clone()).expect("add formation");
        let resolved = hub
            .resolve_formation_apply_xt("速刷boss阵")
            .expect("resolve saved formation");
        assert_eq!(resolved.0, "PJXExtension");
        assert_eq!(resolved.1, "2_2_11");
        assert_eq!(resolved.2["pet_ids"], json!([2523, 2582]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wave13_smart_stop_conditions_recorded_xt_live_formation_and_model_code_work_end_to_end() {
        use aoqi_protocol::{
            decode_model_rules_code, encode_model_rules_code, BattleSummary, ModelTransmogRule,
            QueueStopCondition,
        };

        // 1. All 6 QueueStopCondition modes
        let mut st = QueueStage::new("智能刷关", GrindAction::Run, "ChallengeExtensionV2/1024_1");
        st.repeat = 3;
        st.stop_condition = QueueStopCondition::RepeatCount;
        assert!(!evaluate_stage_stop_condition(&st, None, true, &[], 2).0);
        assert!(evaluate_stage_stop_condition(&st, None, true, &[], 3).0);

        st.stop_condition = QueueStopCondition::Unlimited;
        assert!(!evaluate_stage_stop_condition(&st, None, true, &[], 999).0);

        st.stop_condition = QueueStopCondition::OnWin;
        assert!(!evaluate_stage_stop_condition(&st, None, false, &[], 1).0);
        assert!(evaluate_stage_stop_condition(&st, None, true, &[], 1).0);

        let win_summary = BattleSummary {
            battle_id: 999,
            cmd: "1019_1_0".to_owned(),
            activity_id: Some(100),
            player_a: "我方".to_owned(),
            player_b: "Boss".to_owned(),
            rounds: 2,
            total_actions: 8,
            total_damage_dealt_a: 1_850_000,
            total_damage_dealt_b: 0,
            crit_hits: 4,
            block_hits: 1,
            win_flag: Some(1),
            victory_a: Some(true),
            survival_a: Some(aoqi_protocol::TeamSurvival { alive: 5, total: 5 }),
            survival_b: Some(aoqi_protocol::TeamSurvival { alive: 0, total: 1 }),
            buff_pool_count: 12,
            turn_log: Vec::new(),
        };
        st.stop_condition = QueueStopCondition::AliveExpr;
        st.condition_expr = "all_alive".to_owned();
        assert!(evaluate_stage_stop_condition(&st, Some(&win_summary), true, &[], 1).0);

        st.stop_condition = QueueStopCondition::TraitExpr;
        st.condition_expr = "damage>=1000000 && crit>=3 && rounds<=3 && win==1".to_owned();
        assert!(evaluate_stage_stop_condition(&st, Some(&win_summary), true, &[], 1).0);
        st.condition_expr = "damage>=5000000 && win==1".to_owned();
        assert!(!evaluate_stage_stop_condition(&st, Some(&win_summary), true, &[], 1).0);

        st.stop_condition = QueueStopCondition::OnDropItem;
        st.condition_expr = "无敌星元".to_owned();
        let drops = vec!["金币x5000".to_owned(), "无敌星元x1".to_owned()];
        assert!(evaluate_stage_stop_condition(&st, Some(&win_summary), true, &drops, 1).0);

        // 2. Recorded Xt overrides fallback target_code
        let dir = QueueDirective {
            stage_index: 0,
            stage_id: "rec-1".to_owned(),
            stage_name: "录制测试".to_owned(),
            action: GrindAction::Run,
            target_code: "fallback".to_owned(),
            repeat_index: 0,
            target_repeat: 1,
            formation_name: None,
            cooldown_ms: 500,
            request_headless: false,
            recorded_ext: Some("BossExtension".to_owned()),
            recorded_cmd: Some("88_1".to_owned()),
            recorded_params: Some(json!({"stageId": 42})),
        };
        let (re, rc, rp) = dir.resolve_xt_command();
        assert_eq!((re.as_str(), rc.as_str()), ("BossExtension", "88_1"));
        assert_eq!(rp["stageId"], 42);

        // 3. Live PJXExtension/2_2_10 formation parser (both official fis.fl wire format & fallback)
        let mut world = WorldStateStore::new();
        let official_pkt = make_xt(
            "PJXExtension",
            "2_2_10",
            json!({
                "fis": {
                    "cfid": 1,
                    "fl": [
                        {"id": 1, "lv": 10, "ps": "-1#4521#-1#-1#4890#-1#-1#-1#-1", "p": 400025}
                    ]
                }
            }),
            8900,
        );
        let _ = world.observe_packet(&official_pkt);
        let live_official = world.live_formation().expect("official fis.fl 2_2_10 parsed");
        assert_eq!(live_official.slots.len(), 2);
        assert_eq!(live_official.slots[0].pet_id, 4521);
        assert_eq!(live_official.slots[1].pet_id, 4890);

        let form_pkt = make_xt(
            "PJXExtension",
            "2_2_10",
            json!({
                "formId": 1,
                "pets": [
                    {"pos": 1, "petId": 4521, "name": "秩序圣龙", "power": 52000},
                    {"pos": 5, "petId": 4890, "name": "希望神女", "power": 49500}
                ]
            }),
            9000,
        );
        let _ = world.observe_packet(&form_pkt);
        let live_form = world.live_formation().expect("live 2_2_10 formation parsed");
        assert_eq!(live_form.slots.len(), 2);
        assert_eq!(live_form.slots[0].pet_id, 4521);

        // 4. ModelTransmogRule code encode/decode round-trip
        let rules = vec![
            ModelTransmogRule { source_id: 2582, target_id: 4999 },
            ModelTransmogRule { source_id: 3001, target_id: 5012 },
        ];
        let encoded = encode_model_rules_code(&rules);
        let decoded = decode_model_rules_code(&encoded).expect("decode rules");
        assert_eq!(decoded, rules);
    }

    #[test]
    fn automation_hub_heartbeat_monitor_and_bounded_command_log_ring_buffer() {
        let dir = temp_test_dir("hub_heartbeat_soak");
        let paths = RuntimePaths::from_root(&dir);
        let hub = AutomationHub::from_runtime_paths(&paths, Logger::in_memory());

        // Before any heartbeat, not stale.
        assert_eq!(hub.last_packet_heartbeat_ms(), None);
        assert!(!hub.is_connection_stale(100_000, 30_000));

        // Explicit heartbeat recording & staleness threshold checks.
        hub.record_packet_heartbeat(10_000);
        assert_eq!(hub.last_packet_heartbeat_ms(), Some(10_000));
        assert!(!hub.is_connection_stale(10_000, 30_000));
        assert!(!hub.is_connection_stale(39_999, 30_000));
        assert!(hub.is_connection_stale(40_000, 30_000));
        assert!(hub.is_connection_stale(90_000, 30_000));
        // Zero timeout disables stale detection; backwards clock skew is non-stale.
        assert!(!hub.is_connection_stale(90_000, 0));
        assert!(!hub.is_connection_stale(5_000, 30_000));

        // Observing a live packet refreshes the heartbeat automatically.
        let pkt = make_xt("UserExtension", "heartbeat", json!({"coins": 100}), 85_000);
        hub.observe_packet(&pkt);
        assert_eq!(hub.last_packet_heartbeat_ms(), Some(85_000));
        assert!(!hub.is_connection_stale(95_000, 30_000));
        assert!(hub.is_connection_stale(120_000, 30_000));

        // Bounded command log ring buffer under heavy soak (10,000 results -> strictly capped at 50).
        for i in 0..10_000u32 {
            hub.record_result(format!("cmd-{i}"), true, "ok");
        }
        let st = hub.status_snapshot();
        assert_eq!(st.completed, 10_000);
        assert_eq!(st.recent.len(), RECENT_COMMAND_CAP);
        assert_eq!(st.recent.first().unwrap().label, "cmd-9950");
        assert_eq!(st.recent.last().unwrap().label, "cmd-9999");

        // Bounded pending command queue per tier under runaway submissions.
        for i in 0..(MAX_PENDING_COMMANDS_PER_TIER + 50) {
            hub.submit(AutomationCommand {
                id: format!("q-{i}"),
                kind: "test".to_owned(),
                label: format!("q-{i}"),
                args: json!({}),
                priority: CommandPriority::Normal,
            });
        }
        assert_eq!(hub.status_snapshot().queued, MAX_PENDING_COMMANDS_PER_TIER);
        assert_eq!(hub.pop_next().unwrap().id, "q-50");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mypura_catalog_furnace_formation_code_ranked_guard_and_resource_deltas_work() {
        use aoqi_protocol::{
            check_ranked_fairplay_guard, decode_formation_code, encode_formation_code,
            validate_furnace_recipe, validate_gift_share_url,
        };

        // 1. Legend Stone Furnace exact MyPura validation rules
        assert!(validate_furnace_recipe([0, 1, 2], 7).is_ok());
        assert_eq!(
            validate_furnace_recipe([0, 7, 2], 7).unwrap_err(),
            "炼化原料中包含目标传说石，请检查。"
        );
        assert_eq!(
            validate_furnace_recipe([3, 3, 5], 7).unwrap_err(),
            "检测到放入重复的传说石，请检查！"
        );
        assert_eq!(
            validate_furnace_recipe([255, 255, 255], 7).unwrap_err(),
            "您尚未选择任何炼化原料，请检查。"
        );

        // 2. Formation code round-trip + MYMODEL rejection
        let spec = FormationSpec {
            name: "测试超攻阵".to_owned(),
            tag: "超攻阵".to_owned(),
            slots: vec![
                FormationSlot {
                    slot_index: 1,
                    pet_id: 2523,
                    pet_name: "精灵#2523".to_owned(),
                    power: 52000,
                },
                FormationSlot {
                    slot_index: 5,
                    pet_id: 30098,
                    pet_name: "精灵#30098".to_owned(),
                    power: 61000,
                },
            ],
            notes: String::new(),
        };
        let code = encode_formation_code(&spec);
        let decoded = decode_formation_code(&code).expect("decode AOQI-F1 code");
        assert_eq!(decoded.name, "测试超攻阵");
        assert_eq!(decoded.slots.len(), 2);
        assert_eq!(decoded.slots[0].pet_id, 2523);
        assert!(decode_formation_code("MYMODEL_1234").is_err());

        // 3. Ranked fair-play guard & Gift URL validation
        assert!(check_ranked_fairplay_guard(Some("钻石一3星"), Some(40)).is_ok());
        assert!(check_ranked_fairplay_guard(Some("传说"), Some(40)).is_err());
        assert!(check_ranked_fairplay_guard(Some("黄金一1星"), Some(100)).is_err());
        assert!(validate_gift_share_url("https://aoqi.100bt.com/h5/act?share=abc").is_ok());
        assert!(validate_gift_share_url("https://evil.example.com/x").is_err());

        // 4. WorldStateStore resource delta tracking, CSV export & League member power sorting
        let mut store = WorldStateStore::new();
        store.observe_packet(&make_xt(
            "MaterialExtension",
            "3_1",
            json!({"items": [{"type": 8, "id": 1, "count": 10000}, {"type": 4, "id": 3092, "count": 50}]}),
            10_000,
        ));
        store.observe_packet(&make_xt(
            "MaterialExtension",
            "3_2",
            json!({"items": [{"type": 8, "id": 1, "count": 25000}, {"type": 4, "id": 3092, "count": 80}]}),
            20_000,
        ));
        let snap = store.snapshot();
        assert_eq!(snap.materials.get("金币"), Some(&25000));
        assert_eq!(snap.materials.get("神觉水晶"), Some(&80));
        assert_eq!(snap.material_changes.len(), 2);
        assert_eq!(snap.material_changes[0].delta, 15000);
        let csv = store.export_material_changes_csv();
        assert!(csv.contains("时间,资源名称,变动数量"));
        assert!(csv.contains("金币,+15000"));

        store.observe_packet(&make_xt(
            "LeagueExtension",
            "league_members",
            json!({"members": [
                {"name": "成员乙", "duoduoId": "222", "totalPower": 500000},
                {"name": "成员甲", "duoduoId": "111", "totalPower": 980000}
            ]}),
            30_000,
        ));
        let snap2 = store.snapshot();
        assert_eq!(snap2.alliance_members.len(), 2);
        assert_eq!(snap2.alliance_members[0].name, "成员甲");
        assert_eq!(snap2.alliance_members[0].rank, 1);
    }
}
