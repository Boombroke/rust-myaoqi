use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacketDirection {
    Outbound,
    Inbound,
}

/// Decoded SmartFoxServer / Aoqi `%xt%` or JSON-wrapped extension packet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XtPacket {
    pub direction: PacketDirection,
    pub ext: String,
    pub cmd: String,
    pub room_id: Option<i32>,
    pub params: serde_json::Value,
    pub raw_preview: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Error)]
pub enum XtParseError {
    #[error("empty packet")]
    Empty,
    #[error("unrecognized xt frame format")]
    Unrecognized,
    #[error("invalid json payload: {0}")]
    InvalidJson(#[from] serde_json::Error),
}

/// Parse SmartFoxServer `%xt%...%` text frame OR JSON `{t:"xt", b:{x:ext, r:room, o:{_cmd,...}}}` frame.
pub fn parse_xt_frame(
    raw: &str,
    direction: PacketDirection,
    timestamp_ms: u64,
) -> Result<XtPacket, XtParseError> {
    let trimmed = raw.trim().trim_matches('\0');
    if trimmed.is_empty() {
        return Err(XtParseError::Empty);
    }
    let preview = if trimmed.chars().count() > 240 {
        let mut s: String = trimmed.chars().take(239).collect();
        s.push('…');
        s
    } else {
        trimmed.to_owned()
    };

    // Format 1: SmartFox delimited text frame `%xt%ext%cmd%room%arg1%arg2%`
    if let Some(body) = trimmed.strip_prefix("%xt%") {
        let parts: Vec<&str> = body.trim_end_matches('%').split('%').collect();
        if parts.len() >= 2 {
            let ext = parts[0].to_owned();
            let cmd = parts[1].to_owned();
            let room_id = parts.get(2).and_then(|s| s.parse::<i32>().ok());
            let rest: Vec<serde_json::Value> = parts
                .iter()
                .skip(if room_id.is_some() { 3 } else { 2 })
                .map(|s| {
                    serde_json::from_str::<serde_json::Value>(s)
                        .unwrap_or_else(|_| serde_json::Value::String((*s).to_owned()))
                })
                .collect();
            return Ok(XtPacket {
                direction,
                ext,
                cmd,
                room_id,
                params: serde_json::Value::Array(rest),
                raw_preview: preview,
                timestamp_ms,
            });
        }
    }

    // Format 2: JSON SmartFox envelope `{"t":"xt","b":{"x":"...","c":"...","r":-1,"o":{...}}}`
    // or direct Aoqi payload `{"_cmd":"1019_1_0", ...}`
    if trimmed.starts_with('{') {
        let val: serde_json::Value = serde_json::from_str(trimmed)?;
        if let Some(obj) = val.as_object() {
            if let Some(b) = obj.get("b").and_then(|v| v.as_object()) {
                // SmartFox uses b.p on requests and b.o on replies. Do not
                // treat echoed request arguments as inbound result fields.
                let o = match direction {
                    PacketDirection::Outbound => b.get("p").or_else(|| b.get("o")),
                    PacketDirection::Inbound => b.get("o"),
                }.cloned().unwrap_or(serde_json::Value::Null);
                let cmd = b
                    .get("c")
                    .and_then(|v| v.as_str())
                    .or_else(|| o.get("_cmd").and_then(|v| v.as_str()))
                    .unwrap_or("unknown")
                    .to_owned();
                let room_id = b.get("r").and_then(|v| v.as_i64()).map(|v| v as i32);
                let ext = b.get("x").and_then(|v| v.as_str())
                    .unwrap_or_else(|| infer_extension_from_cmd(&cmd)).to_owned();
                return Ok(XtPacket {
                    direction,
                    ext,
                    cmd,
                    room_id,
                    params: o,
                    raw_preview: preview,
                    timestamp_ms,
                });
            }
            if let Some(cmd) = obj.get("_cmd").and_then(|v| v.as_str()) {
                return Ok(XtPacket {
                    direction,
                    ext: infer_extension_from_cmd(cmd).to_owned(),
                    cmd: cmd.to_owned(),
                    room_id: None,
                    params: val,
                    raw_preview: preview,
                    timestamp_ms,
                });
            }
        }
    }

    Err(XtParseError::Unrecognized)
}

/// Encode an outbound SmartFox JSON Xt envelope.
pub fn encode_xt_json(ext: &str, cmd: &str, room_id: i32, params: &serde_json::Value) -> String {
    let mut obj = match params {
        serde_json::Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    obj.insert("_cmd".to_owned(), serde_json::Value::String(cmd.to_owned()));
    serde_json::json!({
        "t": "xt",
        "b": {
            "x": ext,
            "c": cmd,
            "r": room_id,
            "p": obj
        }
    })
    .to_string()
}

/// Map known Aoqi command prefixes to official extension names.
pub fn infer_extension_from_cmd(cmd: &str) -> &'static str {
    // Direct AMF3/JSON responses carry only _cmd. Commands sharing a numeric
    // family may belong to different extensions, so match those exactly.
    match cmd {
        "1015_1_1" | "1015_1_2" | "1015_2A" | "1015_2B" | "1015_2_M" | "1015_5_2" | "1015_5_3" => return "LeagueExtension",
        "1015_5_1" => return "DonateExtension",
        "1015_4A" => return "LeagueTaskExtension",
        "129_0" | "129_A" | "129_D" | "129_E" | "129_1_4" | "129_1_5" | "ride_list" | "ride_charge" => return "RideExtension",
        "buyStarGift" => return "GiftBagExtension",
        "queryWheel" | "spinWheel" => return "LuckGodExtension",
        "queryTreasure" | "exploreTreasure" => return "TreasureExtension",
        "trove_open" | "golden_egg_free" | "guest_gift_claim" => return "TimelinessActExtension",
        "trove_challenge" => return "ChallengeExtensionV2",
        "furnace_refine" => return "FurnaceExtension",
        // PetClient and Pwhv2Client use extension 2 for both pack and warehouse.
        "2_1_0" | "2_1_1" | "2_1_2" | "2_1_10" | "2_1_11" | "2_1_12" | "2_1_16"
        | "2_1_17" | "2_1_18" | "2_1_25" | "2_1_30" | "2_1_O" | "2_1_P" | "2_1_Q"
        | "2_1_R" | "2_1_S" | "2_2_10" | "2_2_11" | "2_45_0" => return "PJXExtension",
        "league_members" => return "LeagueExtension",
        "rank_match_start" => return "RankArenaExtension",
        "star_hunt_start" => return "StarGodExtension",
        "beast_list" | "beast_hunt_5" | "beast_hunt_50" | "beast_convert" => {
            return "SourceBeastExtension"
        }
        "buy_clothes" => return "ClothesExtension",
        "query_player_info" => return "UserExtension",
        _ => {}
    }
    if cmd.starts_with("2_") {
        "UserExtension"
    } else if cmd.starts_with("3_") {
        "MaterialExtension"
    } else if cmd.starts_with("6_") {
        "TaskExtension"
    } else if cmd.starts_with("16_") {
        "ArenaExtension"
    } else if cmd.starts_with("25_") {
        "HouseExtension"
    } else if cmd.starts_with("39_") {
        "SignInExtension"
    } else if cmd.starts_with("42_") {
        "FarmExtension"
    } else if cmd.starts_with("60_") {
        "RobMedalArenaExtension"
    } else if cmd.starts_with("62_") {
        "MailBoxExtension"
    } else if cmd.starts_with("67_") {
        "DailyTaskExtension"
    } else if cmd.starts_with("98_") {
        "GiftBoxExtension"
    } else if cmd.starts_with("1008_") {
        "TimelinessActExtension"
    } else if cmd.starts_with("1019_") {
        "BattleExtension"
    } else if cmd.starts_with("1024_") {
        "ChallengeExtensionV2"
    } else {
        // Reuse the catalog instead of duplicating its command names. Unknown
        // extensions stay unmatched and cannot complete a pending request.
        for shop in crate::ExchangeShopId::ALL {
            let (ext, query, buy) = shop.xt_extension_and_query();
            if cmd == query || cmd == buy {
                return ext;
            }
        }
        crate::SPIRIT_ACTIVITY_CATALOG
            .iter()
            .chain(crate::WEEKLY_ACTIVITY_CATALOG)
            .chain(crate::PAST_ACTIVITY_CATALOG)
            .find(|entry| entry.cmd == cmd)
            .map_or("GenericExtension", |entry| entry.ext)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_replies_resolve_known_clashing_prefixes_and_catalog_commands() {
        assert_eq!(infer_extension_from_cmd("2_2_10"), "PJXExtension");
        for cmd in ["2_1_10", "2_1_11", "2_1_12", "2_1_O", "2_1_R", "2_1_S"] {
            assert_eq!(infer_extension_from_cmd(cmd), "PJXExtension");
        }
        assert_eq!(infer_extension_from_cmd("1015_5_1"), "DonateExtension");
        assert_eq!(infer_extension_from_cmd("1015_1_1"), "LeagueExtension");
        assert_eq!(infer_extension_from_cmd("1015_1_2"), "LeagueExtension");
        assert_eq!(infer_extension_from_cmd("1015_5_2"), "LeagueExtension");
        assert_eq!(infer_extension_from_cmd("1015_5_100"), "GenericExtension");
        assert_eq!(
            infer_extension_from_cmd("ride_list_other"),
            "GenericExtension"
        );
        for shop in crate::ExchangeShopId::ALL {
            let (ext, query, buy) = shop.xt_extension_and_query();
            assert_eq!(infer_extension_from_cmd(query), ext);
            assert_eq!(infer_extension_from_cmd(buy), ext);
        }
        for entry in crate::SPIRIT_ACTIVITY_CATALOG
            .iter()
            .chain(crate::WEEKLY_ACTIVITY_CATALOG)
            .chain(crate::PAST_ACTIVITY_CATALOG)
        {
            assert_eq!(infer_extension_from_cmd(entry.cmd), entry.ext);
        }
    }

    #[test]
    fn parses_smartfox_percent_xt_frame() {
        let pkt = parse_xt_frame(
            "%xt%TaskExtension%6_4%1%{\"ok\":true}%",
            PacketDirection::Inbound,
            1234,
        )
        .unwrap();
        assert_eq!(pkt.ext, "TaskExtension");
        assert_eq!(pkt.cmd, "6_4");
        assert_eq!(pkt.room_id, Some(1));
        assert_eq!(pkt.params[0]["ok"], true);
    }

    #[test]
    fn parses_direct_battle_json_packet() {
        let pkt = parse_xt_frame(
            r#"{"_cmd":"1019_1_0","ai":4807,"br":{"bi":99}}"#,
            PacketDirection::Inbound,
            5678,
        )
        .unwrap();
        assert_eq!(pkt.ext, "BattleExtension");
        assert_eq!(pkt.cmd, "1019_1_0");
    }

    #[test]
    fn encodes_outbound_xt_json() {
        let raw = encode_xt_json("TaskExtension", "6_0", -1, &serde_json::json!({}));
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["t"], "xt");
        assert_eq!(v["b"]["x"], "TaskExtension");
        assert_eq!(v["b"]["c"], "6_0");
    }

    #[test]
    fn evolution_requests_and_warehouse_replies_keep_direction_specific_data() {
        let raw = encode_xt_json("xt", "1022_1", -1, &serde_json::json!({"pi":4,"ri":97}));
        let out = parse_xt_frame(&raw, PacketDirection::Outbound, 1).unwrap();
        assert_eq!(out.params["ri"], 97);
        assert_eq!(parse_xt_frame(&raw, PacketDirection::Inbound, 1).unwrap().params, serde_json::Value::Null);
        let incoming = r#"{"t":"xt","b":{"o":{"_cmd":"2_1_R","p":{"id":4,"pr":2}}}}"#;
        let pet = parse_xt_frame(incoming, PacketDirection::Inbound, 2).unwrap();
        assert_eq!(pet.ext, "PJXExtension");
        assert_eq!(pet.params["p"]["pr"], 2);
    }
}
