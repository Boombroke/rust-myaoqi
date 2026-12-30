//! Aoqi Legend host compatibility layer, packet stream tap, SHA-256 verified
//! SWF patch manifest framework, and zero-dependency H5 CDP fallback client.

pub mod amf3;
pub mod h5_cdp;
pub mod host_bridge;
pub mod packet_tap;
pub mod patch_manifest;

pub use amf3::{decode_amf3_value, decode_aoqi_binary_frame};

pub use h5_cdp::{
    find_page_target, find_page_ws, CdpClient, EvalValue, TargetInfo, H5_BRIDGE_JS,
};
pub use host_bridge::{
    AoqiHostBridge, HostAction, HostValue, DEFAULT_BASE_URL, DEFAULT_PAGE_URL,
    EXTERNAL_INTERFACE_LOG_CAP,
};
pub use packet_tap::{
    PacketCallback, PacketTap, PacketTapStats, MAX_STREAM_BUFFER_BYTES, RECENT_PACKET_CAP,
};
pub use patch_manifest::{
    glob_match, sha256_hex, PatchEntry, PatchManifest, PatchManifestError, PatchVerifyStatus,
};
