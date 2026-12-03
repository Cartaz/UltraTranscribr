//! Pure domain logic for UltraTranscribr (zero UI/OS/D-Bus/audio-device dependencies).

pub mod audio_math;
pub mod audio_routing;
pub mod constants;
pub mod dictation_activation;
pub mod dictation_metrics;
pub mod dictation_stability;
pub mod inference_scheduler;
pub mod languages;
pub mod meeting_alignment;
pub mod models;
pub mod review_timeline;
pub mod settings;
pub mod text_dedup;
pub mod transcript_export;
pub mod transcript_postprocess;
pub mod transcript_quality;
pub mod word_timing;
