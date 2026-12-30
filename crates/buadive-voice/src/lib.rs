#[cfg(target_os = "linux")]
pub mod audience;
mod backend;
pub use backend::SpeechBackend;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod mlx;
pub mod capture;
pub mod corrector;
#[cfg(target_os = "macos")]
mod echo;
pub mod ffi;
#[cfg(windows)]
pub mod raw_mic;
pub mod resampler;
pub mod ring;
pub mod silero;
pub mod speaker;
pub mod speech_out;
pub mod steerer;
mod turn;
pub mod vad;

pub use capture::{list_input_devices, probe_microphone, rehearse, VoiceEngine, VoiceUiState};
pub use corrector::{ContextSpeechCorrector, CorrectionContext, CorrectionOutcome};
#[cfg(target_os = "macos")]
pub use echo::show_microphone_modes;
pub use ffi::TranscribeEngine;
pub use resampler::Resampler16k;
pub use ring::{AudioRingBuffer, TimestampedFrame};
pub use silero::{SileroVad, VadEngine};
pub use speaker::{extract_voice_embedding, SpeakerProfile, SpeakerVerdict, SpeakerVerifier};
pub use speech_out::SpeechFeedbackGuard;
pub use steerer::{
    classify_dormant_wake, classify_speech_signal, DormantWakeDecision, FinalizedSpeech,
    IncrementalWordSteerer, SteerDecision,
};
pub use vad::SimpleVad;

pub use steerer::next_session;
