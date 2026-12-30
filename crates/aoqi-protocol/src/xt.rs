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
                let ext = b
                    .get("x")
                    .and_then(|v| v.as_str())
                    .unwrap_or("xt")
                    .to_owned();
                let o = b.get("o").cloned().unwrap_or(serde_json::Value::Null);
                let cmd = b
                    .get("c")
                    .and_then(|v| v.as_str())
                    .or_else(|| o.get("_cmd").and_then(|v| v.as_str()))
                    .unwrap_or("unknown")
                    .to_owned();
                let room_id = b.get("r").and_then(|v| v.as_i64()).map(|v| v as i32);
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
        "GenericExtension"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
