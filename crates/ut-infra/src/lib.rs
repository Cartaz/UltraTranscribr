//! Infrastructure layer for UltraTranscribr:
//! persistence (100% Python JSON compatible), native PulseAudio/PipeWire audio,
//! FLAC recording & playback, SYCL whisper-server & ephemeral PyTorch XPU workers,
//! XDG Wayland dictation portals & Klipper, and application controller.

pub mod audio;
pub mod buffer_manager;
pub mod controller;
pub mod gpu_guard;
pub mod history_store;
pub mod media;
pub mod meeting_store;
pub mod paths;
pub mod player;
pub mod portal_dictation;
pub mod recorder;
pub mod self_check;
pub mod settings_store;
pub mod sycl_env;
pub mod whisper;
pub mod whisper_models;
pub mod xpu_worker;
