//! Custom pure-Rust, ultra-low-spec-optimized Aoqi Legend Flash engine built on
//! `vendor/ruffle` (`ruffle_core`, `ruffle_render_wgpu`, `ruffle_frontend_utils`,
//! `ruffle_video_software`).

pub mod controller;
pub mod external;
pub mod navigator;
pub mod postprocess;
pub mod renderer;
mod scene_layers;
pub use scene_layers::battle_scene_dimensions;
pub mod ui_backend;

pub use controller::{
    AoqiFlashEngine, EngineLaunchConfig, EngineMemoryDiagnostics, LowSpecState, TickReport,
};
pub use external::{
    external_to_host, host_to_external, AoqiExternalInterfaceProvider, AoqiFsCommandProvider,
    AoqiLogBackend, AOQI_FLASH_OBJECT_ID,
};
pub use navigator::{
    is_allowed_socket_host, is_cacheable_get_response, AoqiNavigatorBackend, AoqiNavigatorConfig,
    SocketRegistry,
};
pub use postprocess::StagePostProcessor;
pub use renderer::{
    select_wgpu_descriptors, select_wgpu_descriptors_with_info, stage_quality_from_pref,
    LowSpecGpuInit, StageTextureFrame, StageTextureTarget,
};
pub use ui_backend::{
    configure_default_chinese_fonts, font_aliases_for, load_chinese_font_database, AoqiUiBackend,
    SharedUiState,
};
