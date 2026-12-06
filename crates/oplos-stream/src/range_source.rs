use crate::ytdlp::ResolvedStream;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use symphonia_core::io::MediaSource;

const INITIAL_CHUNK_SIZE: u64 = 192 * 1024; // 192 KiB: covers container headers + initial frames in 1 HTTP trip
const PREFETCH_CHUNK_SIZE: u64 = 256 * 1024; // 256 KiB per background Range request
const READ_BLOCK_SIZE: usize = 16 * 1024; // 16 KiB pacing slices
const PREFETCH_TARGET_BYTES_PER_SEC: f64 = 384.0 * 1024.0; // ~3 Mbps cap to prevent router bufferbloat

pub type ReResolveFn = Arc<dyn Fn() -> Result<ResolvedStream, String> + Send + Sync>;

struct StreamTarget {
    direct_url: String,
    headers: HashMap<String, String>,
    re_resolve: Option<ReResolveFn>,
}

#[derive(Clone)]
struct StreamFetcher {
    agent: ureq::Agent,
    target: Arc<Mutex<StreamTarget>>,
}

struct PrefetchState {
    requested_offset: Option<u64>,
    in_flight_offset: Option<u64>,
    ready: Option<(u64, Vec<u8>)>,
    last_error: Option<String>,
    stop: bool,
}

struct PrefetchShared {
    state: Mutex<PrefetchState>,
    cvar: Condvar,
    stop_flag: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

pub struct HttpRangeSource {
    fetcher: StreamFetcher,
    len: u64,
    pos: u64,
    buf: Vec<u8>,
    buf_start: u64,
    prefetch: Arc<PrefetchShared>,
}

pub fn build_native_tls_agent(timeout_secs: u64) -> ureq::Agent {
    build_agent_with_ip_family(timeout_secs, ureq::config::IpFamily::Any)
}

fn build_agent_with_ip_family(timeout_secs: u64, ip_family: ureq::config::IpFamily) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .ip_family(ip_family)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .new_agent()
}

fn url_requires_ipv4(url: &str) -> bool {
    let Some(query) = url.split('?').nth(1) else {
        return false;
    };
    for pair in query.split('&') {
        if let Some(ip) = pair.strip_prefix("ip=") {
            return !ip.is_empty() && !ip.contains(':') && !ip.contains("%3A") && !ip.contains("%3a");
        }
    }
    false
}

fn shared_stream_agent(ipv4_only: bool) -> ureq::Agent {
    static AGENT_ANY: OnceLock<ureq::Agent> = OnceLock::new();
    static AGENT_IPV4: OnceLock<ureq::Agent> = OnceLock::new();
    if ipv4_only {
        AGENT_IPV4
            .get_or_init(|| build_agent_with_ip_family(15, ureq::config::IpFamily::Ipv4Only))
            .clone()
    } else {
        AGENT_ANY
            .get_or_init(|| build_agent_with_ip_family(15, ureq::config::IpFamily::Any))
            .clone()
    }
}

impl StreamFetcher {
    fn new(stream: &ResolvedStream, re_resolve: Option<ReResolveFn>) -> Self {
        let ipv4_only = url_requires_ipv4(&stream.direct_url);
        Self {
            agent: shared_stream_agent(ipv4_only),
            target: Arc::new(Mutex::new(StreamTarget {
                direct_url: stream.direct_url.clone(),
                headers: stream.headers.clone(),
                re_resolve,
            })),
        }
    }

    fn request_range(&self, range: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
        let (url, headers) = {
            let guard = self.target.lock().unwrap();
            (guard.direct_url.clone(), guard.headers.clone())
        };
        let mut req = self.agent.get(&url).header("Range", range);
        for (k, v) in &headers {
            if !k.eq_ignore_ascii_case("range")
                && !k.eq_ignore_ascii_case("host")
                && !k.eq_ignore_ascii_case("accept-encoding")
            {
                req = req.header(k, v);
            }
        }
        req = req.header("Accept-Encoding", "identity");
        if !headers.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
            req = req.header(
                "User-Agent",
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
            );
        }
        req.call().map_err(|e| format!("gagal request stream: {e}"))
    }

    fn refresh_url(&self) -> Result<(), String> {
        let cb = {
            let guard = self.target.lock().unwrap();
            guard
                .re_resolve
                .clone()
                .ok_or_else(|| "URL stream kedaluwarsa (403)".to_string())?
        };
        let fresh = cb()?;
        let mut guard = self.target.lock().unwrap();
        guard.direct_url = fresh.direct_url;
        guard.headers = fresh.headers;
        Ok(())
    }

    fn request_range_with_retry(
        &self,
        range: &str,
        stop_flag: Option<&AtomicBool>,
    ) -> Result<ureq::http::Response<ureq::Body>, String> {
        let mut resp = self.request_range(range)?;
        if resp.status().as_u16() == 403 {
            // YouTube CDN edge tokens frequently take ~0.5-1.5s after extraction to propagate
            for delay_ms in [700_u64, 1200_u64] {
                if stop_flag.is_some_and(|s| s.load(Ordering::Relaxed)) {
                    return Err("stream dibatalkan".into());
                }
                thread::sleep(Duration::from_millis(delay_ms));
                resp = self.request_range(range)?;
                if resp.status().as_u16() != 403 {
                    return Ok(resp);
                }
            }
            if self.refresh_url().is_ok() {
                if stop_flag.is_some_and(|s| s.load(Ordering::Relaxed)) {
                    return Err("stream dibatalkan".into());
                }
                thread::sleep(Duration::from_millis(900));
                resp = self.request_range(range)?;
            }
        }
        Ok(resp)
    }

    fn fetch_range_bytes(
        &self,
        offset: u64,
        chunk_size: u64,
        pace_bps: Option<f64>,
        stop_flag: &AtomicBool,
        gen_guard: Option<(&AtomicU64, u64)>,
    ) -> Result<(Vec<u8>, Option<u64>), String> {
        let end = offset.saturating_add(chunk_size).saturating_sub(1);
        let range = format!("bytes={offset}-{end}");
        let mut resp = self.request_range_with_retry(&range, Some(stop_flag))?;
        let status = resp.status().as_u16();
        if status != 200 && status != 206 {
            return Err(format!("HTTP stream error {status}"));
        }

        let total_len = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.rsplit('/').next())
            .and_then(|s| s.parse::<u64>().ok())
            .or_else(|| {
                resp.headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
            });

        let mut reader = resp.body_mut().as_reader().take(chunk_size);
        let mut out = Vec::with_capacity(chunk_size.min(PREFETCH_CHUNK_SIZE) as usize);
        let mut scratch = [0u8; READ_BLOCK_SIZE];
        let started = Instant::now();

        loop {
            if stop_flag.load(Ordering::Relaxed) {
                return Err("stream dihentikan".into());
            }
            if let Some((gen_atom, expected_gen)) = gen_guard {
                if gen_atom.load(Ordering::Relaxed) != expected_gen {
                    return Err("prefetch dibatalkan karena seek".into());
                }
            }
            let n = reader
                .read(&mut scratch)
                .map_err(|e| format!("gagal baca chunk stream: {e}"))?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&scratch[..n]);

            if let Some(target_bps) = pace_bps {
                if out.len() > READ_BLOCK_SIZE {
                    let expected = Duration::from_secs_f64(out.len() as f64 / target_bps);
                    let elapsed = started.elapsed();
                    if expected > elapsed {
                        let mut rem = expected - elapsed;
                        while !rem.is_zero() {
                            if stop_flag.load(Ordering::Relaxed)
                                || gen_guard.is_some_and(|(g, exp)| g.load(Ordering::Relaxed) != exp)
                            {
                                return Err("prefetch dibatalkan".into());
                            }
                            let slice = rem.min(Duration::from_millis(20));
                            thread::sleep(slice);
                            rem = rem.saturating_sub(slice);
                        }
                    }
                }
            }
        }
        Ok((out, total_len))
    }
}

fn run_prefetch_loop(fetcher: StreamFetcher, shared: Arc<PrefetchShared>, stream_len: u64) {
    loop {
        let (offset, my_gen) = {
            let mut st = shared.state.lock().unwrap();
            loop {
                if st.stop || shared.stop_flag.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(req) = st.requested_offset.take() {
                    if req < stream_len && st.ready.as_ref().is_none_or(|(s, _)| *s != req) {
                        st.in_flight_offset = Some(req);
                        break (req, shared.generation.load(Ordering::Relaxed));
                    }
                }
                st = shared.cvar.wait(st).unwrap();
            }
        };

        let chunk_len = PREFETCH_CHUNK_SIZE.min(stream_len.saturating_sub(offset));
        let res = fetcher.fetch_range_bytes(
            offset,
            chunk_len,
            Some(PREFETCH_TARGET_BYTES_PER_SEC),
            &shared.stop_flag,
            Some((&shared.generation, my_gen)),
        );

        let mut st = shared.state.lock().unwrap();
        st.in_flight_offset = None;
        if !st.stop && shared.generation.load(Ordering::Relaxed) == my_gen {
            match res {
                Ok((bytes, _)) => {
                    st.ready = Some((offset, bytes));
                    st.last_error = None;
                }
                Err(e) => {
                    st.last_error = Some(e);
                }
            }
        }
        shared.cvar.notify_all();
    }
}

impl HttpRangeSource {
    pub fn open(
        stream: &ResolvedStream,
        re_resolve: Option<ReResolveFn>,
    ) -> Result<Self, String> {
        let fetcher = StreamFetcher::new(stream, re_resolve);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (buf, total_len_opt) =
            fetcher.fetch_range_bytes(0, INITIAL_CHUNK_SIZE, None, &stop_flag, None)?;
        let len = total_len_opt.ok_or("panjang stream tidak diketahui")?;

        let shared = Arc::new(PrefetchShared {
            state: Mutex::new(PrefetchState {
                requested_offset: ((buf.len() as u64) < len).then_some(buf.len() as u64),
                in_flight_offset: None,
                ready: None,
                last_error: None,
                stop: false,
            }),
            cvar: Condvar::new(),
            stop_flag,
            generation: Arc::new(AtomicU64::new(0)),
        });

        let fetcher_bg = fetcher.clone();
        let shared_bg = shared.clone();
        let _ = thread::Builder::new()
            .name("oplos-stream-prefetch".into())
            .spawn(move || run_prefetch_loop(fetcher_bg, shared_bg, len));

        Ok(Self {
            fetcher,
            len,
            pos: 0,
            buf,
            buf_start: 0,
            prefetch: shared,
        })
    }

    fn schedule_lookahead(&self) {
        let next_off = self.buf_start + self.buf.len() as u64;
        if next_off >= self.len {
            return;
        }
        let mut st = self.prefetch.state.lock().unwrap();
        let already_ready = st.ready.as_ref().is_some_and(|(s, d)| {
            next_off >= *s && next_off < *s + d.len() as u64
        });
        let already_inflight = st.in_flight_offset.is_some_and(|s| {
            next_off >= s && next_off < s + PREFETCH_CHUNK_SIZE
        });
        if !already_ready && !already_inflight && st.requested_offset != Some(next_off) {
            st.requested_offset = Some(next_off);
            self.prefetch.cvar.notify_all();
        }
    }

    fn ensure_chunk_for_pos(&mut self) -> std::io::Result<()> {
        let target = self.pos;
        if target >= self.len {
            self.buf.clear();
            self.buf_start = target;
            return Ok(());
        }

        // 1. Check if background prefetcher already has it ready or in flight
        {
            let mut st = self.prefetch.state.lock().unwrap();
            if let Some((s, data)) = st.ready.take() {
                if target >= s && target < s + data.len() as u64 {
                    self.buf = data;
                    self.buf_start = s;
                    drop(st);
                    self.schedule_lookahead();
                    return Ok(());
                }
            }
            if let Some(inflight) = st.in_flight_offset {
                if target >= inflight && target < inflight + PREFETCH_CHUNK_SIZE {
                    while st.in_flight_offset.is_some() && !st.stop {
                        st = self.prefetch.cvar.wait(st).unwrap();
                    }
                    if let Some((s, data)) = st.ready.take() {
                        if target >= s && target < s + data.len() as u64 {
                            self.buf = data;
                            self.buf_start = s;
                            drop(st);
                            self.schedule_lookahead();
                            return Ok(());
                        }
                    }
                    if let Some(err) = st.last_error.take() {
                        return Err(std::io::Error::new(std::io::ErrorKind::Other, err));
                    }
                }
            }
            // Cache/prefetch miss (e.g. seek jump): advance generation so stale prefetch cancels cleanly
            self.prefetch.generation.fetch_add(1, Ordering::Relaxed);
            st.ready = None;
            st.requested_offset = None;
        }

        // 2. Fetch small initial slice at seek position immediately, then resume paced prefetch
        let fetch_len = INITIAL_CHUNK_SIZE.min(self.len.saturating_sub(target));
        let (bytes, _) = self
            .fetcher
            .fetch_range_bytes(target, fetch_len, None, &self.prefetch.stop_flag, None)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        self.buf = bytes;
        self.buf_start = target;
        self.schedule_lookahead();
        Ok(())
    }

    pub fn byte_len(&self) -> u64 {
        self.len
    }
}

impl Drop for HttpRangeSource {
    fn drop(&mut self) {
        self.prefetch.stop_flag.store(true, Ordering::Relaxed);
        let mut st = self.prefetch.state.lock().unwrap();
        st.stop = true;
        self.prefetch.cvar.notify_all();
    }
}

impl Read for HttpRangeSource {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let buf_end = self.buf_start + self.buf.len() as u64;
        if self.pos < self.buf_start || self.pos >= buf_end {
            self.ensure_chunk_for_pos()?;
        } else {
            self.schedule_lookahead();
        }
        let avail_start = (self.pos - self.buf_start) as usize;
        if avail_start >= self.buf.len() {
            return Ok(0);
        }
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
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek negatif tidak valid",
            ));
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

pub fn fetch_small_bytes(url: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let agent = build_native_tls_agent(10);
    let mut resp = agent
        .get(url)
        .header("User-Agent", "Oplos/0.1.0")
        .call()
        .ok()?;
    let mut bytes = Vec::with_capacity(64 * 1024);
    resp.body_mut()
        .as_reader()
        .take(max_bytes as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::{url_requires_ipv4, HttpRangeSource};
    use crate::ytdlp::YtDlpManager;
    use std::io::Read;
    use std::path::PathBuf;

    #[test]
    fn detects_ipv4_token_in_stream_url() {
        assert!(url_requires_ipv4(
            "https://rr1---sn.googlevideo.com/videoplayback?expire=123&ip=116.68.162.112&itag=251"
        ));
        assert!(!url_requires_ipv4(
            "https://rr1---sn.googlevideo.com/videoplayback?expire=123&ip=2001%3Adb8%3A%3A1&itag=251"
        ));
        assert!(!url_requires_ipv4("https://example.com/audio.mp3"));
    }

    #[test]
    #[ignore]
    fn live_youtube_range_open() {
        let local_app_data = std::env::var("LOCALAPPDATA").unwrap();
        let bin_dir = PathBuf::from(local_app_data).join("Oplos").join("bin");
        let mgr = YtDlpManager::new(bin_dir, "quickjs".into());
        let resolved = mgr
            .resolve_single("https://youtu.be/90qjM6LC8h4?si=ZbtYir5DPv9lxaG8")
            .expect("yt-dlp resolve");
        let mut src = HttpRangeSource::open(&resolved, None).expect("open range stream");
        let mut buf = [0u8; 4096];
        let n = src.read(&mut buf).expect("read bytes");
        assert!(n > 0);
        println!("LIVE OPEN OK: len={} read_first={n} ext={:?}", src.byte_len(), resolved.ext);
    }

    #[test]
    fn local_range_source_prefetches_and_seeks_accurately() {
        use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
        use std::net::TcpListener;

        let payload: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
        let payload_arc = std::sync::Arc::new(payload);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let p_srv = payload_arc.clone();
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let p = p_srv.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    loop {
                        let mut reader = BufReader::new(&stream);
                        let mut req_line = String::new();
                        if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                            break;
                        }
                        if req_line.trim().is_empty() {
                            break;
                        }
                        let mut range_hdr = None;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                break;
                            }
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                break;
                            }
                            if let Some((k, v)) = trimmed.split_once(':') {
                                if k.eq_ignore_ascii_case("range") {
                                    range_hdr = Some(v.trim().to_string());
                                }
                            }
                        }
                        let total = p.len();
                        let (start, end) = range_hdr
                            .as_deref()
                            .and_then(|r| r.strip_prefix("bytes="))
                            .and_then(|r| r.split_once('-'))
                            .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
                            .unwrap_or((0, total - 1));
                        let end = end.min(total - 1);
                        let slice = &p[start..=end];
                        let resp = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            start, end, total, slice.len()
                        );
                        if stream.write_all(resp.as_bytes()).is_err() {
                            break;
                        }
                        if stream.write_all(slice).is_err() {
                            break;
                        }
                        break;
                    }
                });
            }
        });
        drop(srv);

        let resolved = crate::ytdlp::ResolvedStream {
            page_url: "http://example.com".into(),
            direct_url: format!("http://{addr}/audio.bin"),
            headers: Default::default(),
            title: "test".into(),
            artist: None,
            album: None,
            extractor: None,
            remote_id: None,
            thumb_url: None,
            duration_ms: None,
            ext: None,
        };
        let mut src = HttpRangeSource::open(&resolved, None).expect("open local stream");
        assert_eq!(src.byte_len(), payload_arc.len() as u64);

        let mut all = Vec::new();
        src.read_to_end(&mut all).expect("sequential read across prefetch");
        assert_eq!(all.as_slice(), payload_arc.as_slice());

        let jump = 100 * 1024;
        src.seek(SeekFrom::Start(jump as u64)).unwrap();
        let mut tail = Vec::new();
        src.read_to_end(&mut tail).unwrap();
        assert_eq!(tail.as_slice(), &payload_arc[jump..]);
    }
}
