use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Async, FixedAsync, Indexing, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};
use std::path::Path;
use std::sync::OnceLock;
use symphonia::core::audio::{Audio, GenericAudioBufferRef};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::common::Tier;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, Timestamp};

pub const TARGET_SR: u32 = 48_000;

fn codec_registry() -> &'static CodecRegistry {
    static REG: OnceLock<CodecRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut reg = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut reg);
        reg.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(Tier::Fallback);
        reg
    })
}

pub struct SymphoniaDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    src_sr: u32,
    src_channels: usize,
    resampler: Option<Async<f32>>,
    resample_in: Vec<f32>,
    resample_out: Vec<f32>,
    resample_out_max_frames: usize,
    out_fifo: Vec<f32>,
    out_pos: usize,
    duration_ms: i64,
    eof: bool,
}

pub type LocalDecoder = SymphoniaDecoder;

impl SymphoniaDecoder {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path)
            .map_err(|e| format!("gagal membuka file audio {:?}: {e}", path))?;
        let ext = path.extension().and_then(|e| e.to_str());
        Self::from_media_source(Box::new(file), ext)
    }

    pub fn from_media_source(
        source: Box<dyn MediaSource>,
        ext_hint: Option<&str>,
    ) -> Result<Self, String> {
        let mss = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = ext_hint {
            hint.with_extension(ext);
        }

        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| format!("format audio tidak dikenali: {e}"))?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or("tidak ada track audio di dalam media")?
            .clone();

        let audio_params = match &track.codec_params {
            Some(CodecParameters::Audio(p)) => p.clone(),
            _ => return Err("parameter codec audio tidak tersedia".into()),
        };

        let src_sr = audio_params.sample_rate.unwrap_or(48_000);
        let src_channels = audio_params
            .channels
            .as_ref()
            .map(|c| c.count())
            .unwrap_or(2)
            .max(1);

        let duration_ms = track
            .duration
            .and_then(|d| {
                let tb = track.time_base?;
                let ts = i64::try_from(d.get()).ok()?;
                tb.calc_time(Timestamp::new(ts))
            })
            .or_else(|| {
                track.num_frames.and_then(|n| {
                    if src_sr > 0 {
                        Time::try_from_secs_f64(n as f64 / src_sr as f64)
                    } else {
                        None
                    }
                })
            })
            .map(|t| (t.as_secs_f64() * 1000.0).round() as i64)
            .unwrap_or(0);

        let decoder = codec_registry()
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default().gapless(true))
            .map_err(|e| format!("decoder tidak mendukung codec ini: {e}"))?;

        let (resampler, resample_out, resample_out_max_frames) = if src_sr != TARGET_SR {
            let params = SincInterpolationParameters {
                sinc_len: 128,
                f_cutoff: Some(0.95),
                interpolation: SincInterpolationType::Linear,
                oversampling_factor: 128,
                window: WindowFunction::BlackmanHarris2,
            };
            let ratio = TARGET_SR as f64 / src_sr as f64;
            let r = Async::<f32>::new_sinc(ratio, 1.1, &params, 1024, 2, FixedAsync::Input)
                .map_err(|e| format!("gagal buat resampler: {e}"))?;
            let out_frames = r.output_frames_max();
            (Some(r), vec![0.0_f32; out_frames * 2], out_frames)
        } else {
            (None, Vec::new(), 0)
        };

        Ok(Self {
            format,
            decoder,
            track_id: track.id,
            src_sr,
            src_channels,
            resampler,
            resample_in: Vec::with_capacity(4096),
            resample_out,
            resample_out_max_frames,
            out_fifo: Vec::with_capacity(16_384),
            out_pos: 0,
            duration_ms,
            eof: false,
        })
    }

    pub fn duration_ms(&self) -> i64 {
        self.duration_ms
    }

    pub fn seek_ms(&mut self, target_ms: u64) -> Result<i64, String> {
        let secs = (target_ms / 1000) as i64;
        let nanos = ((target_ms % 1000) * 1_000_000) as u32;
        let time = Time::try_new(secs, nanos).ok_or("waktu seek tidak valid")?;
        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| format!("gagal seek: {e}"))?;

        self.decoder.reset();
        if let Some(r) = &mut self.resampler {
            r.reset();
        }
        self.resample_in.clear();
        self.out_fifo.clear();
        self.out_pos = 0;
        self.eof = false;

        let actual_ms =
            ((seeked.actual_ts.get() as f64 / self.src_sr.max(1) as f64) * 1000.0) as i64;
        Ok(actual_ms)
    }

    pub fn read_interleaved_48k(&mut self, dst: &mut [f32]) -> usize {
        let mut written = 0usize;
        while written < dst.len() {
            if self.out_pos < self.out_fifo.len() {
                let avail = self.out_fifo.len() - self.out_pos;
                let take = avail.min(dst.len() - written);
                dst[written..written + take]
                    .copy_from_slice(&self.out_fifo[self.out_pos..self.out_pos + take]);
                self.out_pos += take;
                written += take;
                if self.out_pos >= self.out_fifo.len() {
                    self.out_fifo.clear();
                    self.out_pos = 0;
                }
                continue;
            }

            if self.eof {
                break;
            }

            if !self.decode_next_chunk() {
                self.eof = true;
                self.flush_resampler();
                if self.out_fifo.is_empty() {
                    break;
                }
            }
        }
        written
    }

    fn decode_next_chunk(&mut self) -> bool {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return false,
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(SymphoniaError::IoError(ref e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return false;
                }
                Err(_) => return false,
            };

            if packet.track_id != self.track_id {
                continue;
            }

            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    if decoded.frames() == 0 {
                        continue;
                    }
                    push_decoded_stereo(
                        &decoded,
                        self.src_channels,
                        &mut self.resampler,
                        &mut self.resample_in,
                        &mut self.resample_out,
                        self.resample_out_max_frames,
                        &mut self.out_fifo,
                    );
                    return true;
                }
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(_) => return false,
            }
        }
    }

    fn flush_resampler(&mut self) {
        let Some(r) = &mut self.resampler else { return };
        if self.resample_in.is_empty() {
            return;
        }
        let partial_frames = self.resample_in.len() / 2;
        let needed_frames = r.input_frames_next();
        if self.resample_in.len() < needed_frames * 2 {
            self.resample_in.resize(needed_frames * 2, 0.0);
        }
        if let (Ok(in_slice), Ok(mut out_slice)) = (
            InterleavedSlice::new(&self.resample_in, 2, needed_frames),
            InterleavedSlice::new_mut(&mut self.resample_out, 2, self.resample_out_max_frames),
        ) {
            let indexing = Indexing::new().partial_len(partial_frames);
            if let Ok((_, out_frames)) =
                r.process_into_buffer(&in_slice, &mut out_slice, Some(&indexing))
            {
                self.out_fifo
                    .extend_from_slice(&self.resample_out[..out_frames * 2]);
            }
        }
        self.resample_in.clear();
    }
}

fn push_decoded_stereo(
    decoded: &GenericAudioBufferRef<'_>,
    src_channels: usize,
    resampler: &mut Option<Async<f32>>,
    resample_in: &mut Vec<f32>,
    resample_out: &mut [f32],
    resample_out_max_frames: usize,
    out_fifo: &mut Vec<f32>,
) {
    let Some(r) = resampler.as_mut() else {
        append_as_stereo_f32(decoded, src_channels, out_fifo);
        return;
    };

    append_as_stereo_f32(decoded, src_channels, resample_in);
    let mut needed_frames = r.input_frames_next();
    while resample_in.len() >= needed_frames * 2 {
        if let (Ok(in_slice), Ok(mut out_slice)) = (
            InterleavedSlice::new(&resample_in[..needed_frames * 2], 2, needed_frames),
            InterleavedSlice::new_mut(resample_out, 2, resample_out_max_frames),
        ) {
            if let Ok((_, out_frames)) = r.process_into_buffer(&in_slice, &mut out_slice, None) {
                out_fifo.extend_from_slice(&resample_out[..out_frames * 2]);
            }
        }
        resample_in.drain(..needed_frames * 2);
        needed_frames = r.input_frames_next();
    }
}

fn append_as_stereo_f32(
    decoded: &GenericAudioBufferRef<'_>,
    fallback_channels: usize,
    dst: &mut Vec<f32>,
) {
    let frames = decoded.frames();
    let _channels = decoded.spec().channels().count().max(fallback_channels).max(1);
    dst.reserve(frames * 2);

    macro_rules! convert {
        ($buf:expr, $norm:expr) => {{
            let Some(ch0) = $buf.plane(0) else { return };
            let ch1 = $buf.plane(1).unwrap_or(ch0);
            for i in 0..frames {
                dst.push($norm(ch0[i]));
                dst.push($norm(ch1[i]));
            }
        }};
    }

    match decoded {
        GenericAudioBufferRef::F32(b) => convert!(b, |s: f32| s),
        GenericAudioBufferRef::F64(b) => convert!(b, |s: f64| s as f32),
        GenericAudioBufferRef::S16(b) => convert!(b, |s: i16| s as f32 / 32768.0),
        GenericAudioBufferRef::S32(b) => convert!(b, |s: i32| s as f32 / 2_147_483_648.0),
        GenericAudioBufferRef::S24(b) => convert!(b, |s: symphonia::core::audio::sample::i24| {
            s.inner() as f32 / 8_388_608.0
        }),
        GenericAudioBufferRef::S8(b) => convert!(b, |s: i8| s as f32 / 128.0),
        GenericAudioBufferRef::U8(b) => convert!(b, |s: u8| (s as f32 - 128.0) / 128.0),
        GenericAudioBufferRef::U16(b) => convert!(b, |s: u16| (s as f32 - 32768.0) / 32768.0),
        GenericAudioBufferRef::U24(b) => convert!(b, |s: symphonia::core::audio::sample::u24| {
            (s.inner() as f32 - 8_388_608.0) / 8_388_608.0
        }),
        GenericAudioBufferRef::U32(b) => convert!(b, |s: u32| {
            ((s as f64 - 2_147_483_648.0) / 2_147_483_648.0) as f32
        }),
    }
}
