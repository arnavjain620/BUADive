//! Common capture and CLI surface for native GGUF models and Apple's MLX.
use crate::ffi::TranscribeEngine;
use anyhow::Result;

pub enum SpeechBackend {
    Native(TranscribeEngine),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Mlx(crate::mlx::Worker),
}

impl SpeechBackend {
    pub fn load_for_voice(cfg: &buadive_core::VoiceConfig) -> Result<Self> {
        if let Some(spec) = cfg.stt_model_path.strip_prefix("mlx:") {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            return Ok(Self::Mlx(crate::mlx::Worker::load(spec)?));
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            anyhow::bail!("MLX requires an Apple Silicon Mac ({spec})");
        }
        Ok(Self::Native(TranscribeEngine::load_for_voice(cfg)?))
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn decoded_through_pause(&self) -> bool {
        match self {
            Self::Native(e) => e.decoded_through_pause(),
        }
    }

    pub fn failed(&self) -> bool {
        match self {
            Self::Native(_) => false,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.failed,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Native(e) => format!("{} (transcribe.cpp {})", e.model_label(), e.version()),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(_) => "Parakeet · MLX".into(),
        }
    }

    pub fn allows_fuzzy_names(&self) -> bool {
        match self {
            Self::Native(e) => e.allows_fuzzy_names(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(_) => true,
        }
    }

    /// Call when the microphone turns on, before anyone speaks.
    pub fn wake(&mut self) {
        match self {
            Self::Native(_) => {}
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.wake(),
        }
    }

    pub fn begin_stream(&mut self) -> Result<()> {
        match self {
            Self::Native(e) => e.begin_stream(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.begin(),
        }
    }

    pub fn feed_voiced(&mut self, pcm: &[f32], voiced: bool) -> Result<String> {
        match self {
            Self::Native(e) => e.feed_voiced(pcm, voiced),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.feed(pcm),
        }
    }

    pub fn finalize(&mut self) -> Result<String> {
        match self {
            Self::Native(e) => e.finalize(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.finish(),
        }
    }

    pub fn reset(&mut self) {
        match self {
            Self::Native(e) => e.reset(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.reset(),
        }
    }
}
