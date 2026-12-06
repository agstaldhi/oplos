pub mod decoder;
pub mod eq;
pub mod mixer;
pub mod silence;
pub mod visualizer;
pub mod wasapi;

pub use decoder::{LocalDecoder, SymphoniaDecoder};
pub use eq::{BiquadCoeffs, Equalizer10, PeakLimiter};
pub use mixer::{AudioEngineEvent, AudioEngineHandle, AudioSourceInput};
pub use silence::{analyze_tail_silence, detect_last_audio_in_pcm, StreamSilenceMonitor};
pub use visualizer::{VisualizerSnapshot, VisualizerTelemetry, VIS_BANDS, VIS_WAVE_POINTS};
pub use wasapi::{enumerate_render_devices, resolve_default_device_id, DeviceEvent, DeviceWatcher};
