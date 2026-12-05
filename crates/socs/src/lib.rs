mod audio_mix;
pub mod engine;
pub mod hotkey;
pub mod ipc;
pub mod library;
mod media;
#[cfg(target_os = "linux")]
mod linux_dma;
mod ring;
pub mod settings;

#[cfg(target_os = "linux")]
mod platform;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod platform;

#[cfg(target_os = "linux")]
pub const LINUX_APP_ID: &str = "io.socs.app";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
}
