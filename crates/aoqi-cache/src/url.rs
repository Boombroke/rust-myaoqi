//! Official Aoqi Legend URL version parsing and `LoaderIndexedDB` `infoV` helpers.
//!
//! Mirrors `LoaderIndexedDB.prototype.divUrl` and `LoaderIndexedDB.prototype.infoV`
//! in `tools/aoqi.js`.

/// Splits a versioned Aoqi asset URL into `(relative_path, url_version)`.
///
/// Matches the official `aoqi.js` `LoaderIndexedDB.prototype.divUrl` pattern
/// `/([^~]+)~(\d+)(.+)/`:
/// - `http://aoqi.100bt.com/play/common~20260618.swf` with base
///   `http://aoqi.100bt.com/play/` -> `Some(("common.swf", "20260618"))`
/// - Relative URLs such as `ui/login~20260618.swf` also work regardless of `base_path`.
///
/// Returns `None` if `url_wv` does not contain a non-empty prefix before `~`,
/// one or more ASCII digits immediately after `~`, and a non-empty suffix after the digits.
pub fn div_aoqi_url(url_wv: &str, base_path: &str) -> Option<(String, String)> {
    let (prefix, after_tilde) = url_wv.split_once('~')?;
    if prefix.is_empty() {
        return None;
    }

    let digit_len = after_tilde
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digit_len == 0 {
        return None;
    }

    let url_ver = &after_tilde[..digit_len];
    let suffix = &after_tilde[digit_len..];
    if suffix.is_empty() {
        return None;
    }

    let mut unversioned = String::with_capacity(prefix.len() + suffix.len());
    unversioned.push_str(prefix);
    unversioned.push_str(suffix);

    let r_path = if base_path.is_empty() {
        unversioned
    } else {
        unversioned.replacen(base_path, "", 1)
    };

    Some((r_path, url_ver.to_string()))
}

/// Formats a `hotMap` JSON value identically to JavaScript string concatenation
/// (`urlVer + "_" + this._hotMap[rPath]` in `aoqi.js`).
pub(crate) fn format_hot_value(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

/// Computes the official `LoaderIndexedDB.prototype.infoV` version tag:
/// `"{url_ver}_{hot_val}"`.
pub(crate) fn compute_info_v(url_ver: &str, hot_val: &serde_json::Value) -> String {
    format!("{url_ver}_{}", format_hot_value(hot_val))
}
