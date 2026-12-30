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

    /// Loads a model that was put away, without waiting where that is possible. Speech heard in the
    /// meantime is kept.
    pub fn load_again(cfg: &buadive_core::VoiceConfig) -> Result<Self> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let Some(spec) = cfg.stt_model_path.strip_prefix("mlx:") {
            return Ok(Self::Mlx(crate::mlx::Worker::start_loading(spec)?));
        }
        Self::load_for_voice(cfg)
    }

    /// Whether `settle` and `settled` work, and the text shows if a sentence is finished.
    pub fn marks_sentence_ends(&self) -> bool {
        !matches!(self, Self::Native(_))
    }

    /// The user went quiet.
    pub fn settle(&mut self) {
        match self {
            Self::Native(_) => {}
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.settle(),
        }
    }

    /// The user went on talking.
    pub fn resume(&mut self) {
        match self {
            Self::Native(_) => {}
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.resume(),
        }
    }

    /// The text of everything said, once it is ready after `settle`.
    pub fn settled(&self) -> Option<&str> {
        match self {
            Self::Native(_) => None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.settled(),
        }
    }

    /// How many samples of this utterance the recognized words cover.
    pub fn covered(&self) -> usize {
        match self {
            Self::Native(_) => 0,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.covered(),
        }
    }

    /// Call while the microphone is on and nobody is speaking.
    pub fn keep_warm(&mut self) -> Result<()> {
        match self {
            Self::Native(_) => Ok(()),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.keep_warm(),
        }
    }

    /// The model is still loading or being read back into memory.
    pub fn slow(&self) -> bool {
        match self {
            Self::Native(_) => false,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::Mlx(e) => e.slow(),
        }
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
