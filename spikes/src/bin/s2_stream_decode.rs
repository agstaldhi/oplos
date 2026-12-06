use std::io::{Read, Seek, SeekFrom};
use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::common::Tier;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;
use symphonia::core::formats::TrackType;

struct HttpRangeSource {
    agent: ureq::Agent,
    url: String,
    len: u64,
    pos: u64,
    buf: Vec<u8>,
    buf_start: u64,
    chunk_size: u64,
    range_requests: usize,
}

impl HttpRangeSource {
    fn open(url: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent();
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";
        let mut resp = agent
            .get(url)
            .header("User-Agent", ua)
            .header("Accept", "*/*")
            .header("Accept-Language", "en-us,en;q=0.5")
            .header("Range", "bytes=0-524287")
            .call()?;
        let len: u64 = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit('/').next())
            .and_then(|s| s.parse().ok())
            .or_else(|| {
                resp.headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse().ok())
            })
            .ok_or("missing content-range/content-length")?;
        let mut buf = Vec::with_capacity(1024 * 1024);
        resp.body_mut().as_reader().read_to_end(&mut buf)?;
        Ok(Self {
            agent,
            url: url.to_string(),
            len,
            pos: 0,
            buf,
            buf_start: 0,
            chunk_size: 512 * 1024,
            range_requests: 1,
        })
    }

    fn fetch_chunk(&mut self, offset: u64) -> std::io::Result<()> {
        if offset >= self.len {
            self.buf.clear();
            self.buf_start = offset;
            return Ok(());
        }
        let end = (offset + self.chunk_size - 1).min(self.len - 1);
        let range = format!("bytes={offset}-{end}");
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";
        let mut resp = self
            .agent
            .get(&self.url)
            .header("User-Agent", ua)
            .header("Accept", "*/*")
            .header("Accept-Language", "en-us,en;q=0.5")
            .header("Range", &range)
            .call()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
        self.buf.clear();
        resp.body_mut()
            .as_reader()
            .read_to_end(&mut self.buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
        self.buf_start = offset;
        self.range_requests += 1;
        Ok(())
    }
}

impl Read for HttpRangeSource {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let buf_end = self.buf_start + self.buf.len() as u64;
        if self.pos < self.buf_start || self.pos >= buf_end {
            self.fetch_chunk(self.pos)?;
        }
        let avail_start = (self.pos - self.buf_start) as usize;
        let avail = &self.buf[avail_start..];
        let n = avail.len().min(out.len());
        out[..n].copy_from_slice(&avail[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for HttpRangeSource {
    fn seek(&mut self, style: SeekFrom) -> std::io::Result<u64> {
        let next = match style {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::Current(d) => self.pos as i64 + d,
            SeekFrom::End(d) => self.len as i64 + d,
        };
        if next < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

impl MediaSource for HttpRangeSource {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

fn buffer_frames(buf: &GenericAudioBufferRef<'_>) -> usize {
    buf.frames()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("Usage: s2_stream_decode <http-url-or-file-path> [ext]");
        std::process::exit(2);
    });
    let ext = std::env::args().nth(2);

    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    codecs.register_audio_decoder_at_tier::<symphonia_opus::OpusDecoder>(Tier::Fallback);

    let mss = if url.starts_with("http://") || url.starts_with("https://") {
        let src = HttpRangeSource::open(&url)?;
        println!("HTTP content-length: {} bytes", src.len);
        MediaSourceStream::new(Box::new(src), Default::default())
    } else {
        let file = std::fs::File::open(&url)?;
        MediaSourceStream::new(Box::new(file), Default::default())
    };

    let mut hint = Hint::new();
    if let Some(e) = ext {
        hint.with_extension(&e);
    }

    let mut format = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no default audio track")?
        .clone();
    let audio_params = match &track.codec_params {
        Some(CodecParameters::Audio(p)) => p.clone(),
        _ => return Err("default track has no audio codec params".into()),
    };
    println!(
        "TRACK: id={} codec={} sr={:?} channels={:?} frames={:?}",
        track.id,
        audio_params.codec,
        audio_params.sample_rate,
        audio_params.channels,
        track.num_frames
    );

    let mut decoder = codecs.make_audio_decoder(&audio_params, &AudioDecoderOptions::default().gapless(true))?;
    let mut packets = 0usize;
    let mut frames = 0usize;
    while packets < 25 {
        let Some(packet) = format.next_packet()? else {
            break;
        };
        if packet.track_id != track.id {
            continue;
        }
        let decoded = decoder.decode(&packet)?;
        frames += buffer_frames(&decoded);
        packets += 1;
    }
    println!("Decoded initial {packets} packets -> {frames} frames");

    let seek_time = Time::try_new(10, 0).ok_or("invalid seek time")?;
    let seek_res = format.seek(
        SeekMode::Accurate,
        SeekTo::Time {
            time: seek_time,
            track_id: Some(track.id),
        },
    );
    match seek_res {
        Ok(seeked) => {
            decoder.reset();
            if let Some(p) = format.next_packet()? {
                let d = decoder.decode(&p)?;
                let f = buffer_frames(&d);
                println!("SEEK 10s OK -> actual_ts={} required_ts={} next_packet_frames={}", seeked.actual_ts, seeked.required_ts, f);
            }
        }
        Err(e) => {
            println!("SEEK 10s ERR: {e}");
        }
    }

    Ok(())
}
