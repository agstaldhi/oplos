use rubato::audioadapter_buffers::direct::InterleavedSlice;
use oplos_core::{DeviceFormFactor, DeviceInfo};
use rtrb::{Consumer, Producer, RingBuffer};
use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::core::{implement, w, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
    PKEY_AudioEndpoint_FormFactor, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE, DEVICE_STATE_ACTIVE,
    EDataFlow, ERole, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject,
};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: windows::core::GUID =
    windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

pub fn enumerate_render_devices(active_id: Option<&str>) -> Vec<DeviceInfo> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = enumerate_inner(active_id);
        if com_ok {
            CoUninitialize();
        }
        res.unwrap_or_default()
    }
}

unsafe fn enumerate_inner(active_id: Option<&str>) -> windows::core::Result<Vec<DeviceInfo>> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let default_id = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .and_then(|d| d.GetId())
            .and_then(|s| s.to_string().map_err(|_| windows::core::Error::empty()))
            .unwrap_or_default();

        let collection = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let count = collection.GetCount()?;
        let mut out = Vec::with_capacity(count as usize);

        for i in 0..count {
            let Ok(dev) = collection.Item(i) else { continue };
            let Ok(id_pwstr) = dev.GetId() else { continue };
            let endpoint_id = id_pwstr.to_string().unwrap_or_default();
            CoTaskMemFree(Some(id_pwstr.0 as _));

            let store = dev.OpenPropertyStore(STGM_READ).ok();
            let friendly_name = store
                .as_ref()
                .and_then(|s| s.GetValue(&PKEY_Device_FriendlyName).ok())
                .map(|v| v.to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Perangkat Audio {}", i + 1));

            let form_factor = store
                .as_ref()
                .and_then(|s| s.GetValue(&PKEY_AudioEndpoint_FormFactor).ok())
                .map(|v| {
                    let raw = v.Anonymous.Anonymous.Anonymous.uiVal;
                    match raw {
                        3 | 4 => DeviceFormFactor::Headphones,
                        8 | 9 => DeviceFormFactor::Hdmi,
                        1 | 2 => DeviceFormFactor::Speakers,
                        _ => DeviceFormFactor::Unknown,
                    }
                })
                .unwrap_or(DeviceFormFactor::Unknown);

            let (sample_rate, channels) = dev
                .Activate::<IAudioClient>(CLSCTX_ALL, None)
                .and_then(|c| c.GetMixFormat().map(|p| (c, p)))
                .map(|(_, ptr)| {
                    let wf = &*ptr;
                    let sr = wf.nSamplesPerSec;
                    let ch = wf.nChannels;
                    CoTaskMemFree(Some(ptr as _));
                    (sr, ch)
                })
                .unwrap_or((48_000, 2));

            let is_default = !default_id.is_empty() && endpoint_id == default_id;
            let is_active = match active_id {
                Some(aid) => endpoint_id == aid,
                None => is_default,
            };

            out.push(DeviceInfo {
                endpoint_id,
                friendly_name,
                is_default,
                is_active,
                form_factor,
                sample_rate,
                channels,
            });
        }
        Ok(out)
    }
}

pub fn resolve_default_device_id() -> Option<String> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let enumerator: Option<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
        let id = enumerator
            .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eConsole).ok())
            .and_then(|d| d.GetId().ok())
            .and_then(|p| {
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as _));
                s
            });
        if com_ok {
            CoUninitialize();
        }
        id
    }
}

#[derive(Debug, Clone)]
pub enum DeviceEvent {
    TopologyChanged,
    DefaultChanged(String),
}

#[implement(IMMNotificationClient)]
struct NotifClient {
    tx: Sender<DeviceEvent>,
}

impl IMMNotificationClient_Impl for NotifClient_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        let _ = self.tx.send(DeviceEvent::TopologyChanged);
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        let _ = self.tx.send(DeviceEvent::TopologyChanged);
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        let _ = self.tx.send(DeviceEvent::TopologyChanged);
        Ok(())
    }
    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        id: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eConsole {
            if let Ok(s) = unsafe { id.to_string() } {
                let _ = self.tx.send(DeviceEvent::DefaultChanged(s));
            }
        }
        Ok(())
    }
    fn OnPropertyValueChanged(
        &self,
        _id: &PCWSTR,
        _key: &windows::Win32::Foundation::PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

pub struct DeviceWatcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DeviceWatcher {
    pub fn start(tx: Sender<DeviceEvent>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = stop.clone();
        let handle = thread::Builder::new()
            .name("oplos-devwatch".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                if let Ok(enumerator) =
                    CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                {
                    let client: IMMNotificationClient = NotifClient { tx }.into();
                    let _ = enumerator.RegisterEndpointNotificationCallback(&client);
                    while !stop_c.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(250));
                    }
                    let _ = enumerator.UnregisterEndpointNotificationCallback(&client);
                }
                CoUninitialize();
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct PreparedSink {
    pub endpoint_id: String,
    pub latency_ms: f64,
    pub mix_rate: u32,
    pub producer: Producer<f32>,
    pub underrun_count: Arc<AtomicU64>,
    pub invalidated: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
    pub fade_out: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PreparedSink {
    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn spawn_wasapi_sink(endpoint_id: Option<&str>) -> Result<PreparedSink, String> {
    let target_id = endpoint_id.map(str::to_string);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(String, f64, u32, Producer<f32>, Arc<AtomicU64>, Arc<AtomicBool>, Arc<AtomicBool>, Arc<AtomicBool>), String>>();

    let handle = thread::Builder::new()
        .name("oplos-wasapi".into())
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Err(e) = run_sink_thread(target_id.as_deref(), ready_tx) {
                log::warn!("WASAPI sink thread berhenti: {e}");
            }
            CoUninitialize();
        })
        .map_err(|e| format!("gagal membuat thread WASAPI: {e}"))?;

    let info = ready_rx
        .recv()
        .map_err(|_| "thread WASAPI berhenti sebelum siap".to_string())??;

    Ok(PreparedSink {
        endpoint_id: info.0,
        latency_ms: info.1,
        mix_rate: info.2,
        producer: info.3,
        underrun_count: info.4,
        invalidated: info.5,
        stop: info.6,
        fade_out: info.7,
        handle: Some(handle),
    })
}

unsafe fn run_sink_thread(
    endpoint_id: Option<&str>,
    ready_tx: Sender<Result<(String, f64, u32, Producer<f32>, Arc<AtomicU64>, Arc<AtomicBool>, Arc<AtomicBool>, Arc<AtomicBool>), String>>,
) -> Result<(), String> {
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance MMDeviceEnumerator gagal: {e}"))?;

    let device: IMMDevice = match endpoint_id {
        Some(id) => {
            let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
            enumerator
                .GetDevice(PCWSTR(wide.as_ptr()))
                .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
                .map_err(|e| format!("gagal membuka perangkat output: {e}"))?
        }
        None => enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("tidak ada perangkat output default: {e}"))?,
    };

    let actual_id = device
        .GetId()
        .ok()
        .and_then(|p| {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as _));
            s
        })
        .unwrap_or_default();

    let client: IAudioClient = device
        .Activate(CLSCTX_ALL, None)
        .map_err(|e| format!("Activate IAudioClient gagal: {e}"))?;

    let mix_ptr = client
        .GetMixFormat()
        .map_err(|e| format!("GetMixFormat gagal: {e}"))?;
    let mix = *mix_ptr;
    let sr = mix.nSamplesPerSec;
    let ch = mix.nChannels.max(1) as usize;
    let is_float = is_ieee_float_format(mix_ptr);

    let mut default_period = 0i64;
    let mut min_period = 0i64;
    let _ = client.GetDevicePeriod(Some(&mut default_period), Some(&mut min_period));
    let req_hns = default_period.max(200_000);

    let mut event_driven = true;
    let mut init_res = client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
        req_hns,
        0,
        mix_ptr,
        None,
    );
    if let Err(ref e) = init_res {
        if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED {
            let aligned_frames = client.GetBufferSize().unwrap_or(960);
            let aligned_hns = ((aligned_frames as f64 * 10_000_000.0) / sr as f64).round() as i64;
            init_res = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                aligned_hns,
                0,
                mix_ptr,
                None,
            );
        }
    }
    if init_res.is_err() {
        event_driven = false;
        init_res = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            0,
            req_hns,
            0,
            mix_ptr,
            None,
        );
    }
    if let Err(e) = init_res {
        CoTaskMemFree(Some(mix_ptr as _));
        let msg = format!("IAudioClient::Initialize gagal: {e}");
        let _ = ready_tx.send(Err(msg.clone()));
        return Err(msg);
    }

    let event_handle: Option<HANDLE> = if event_driven {
        match CreateEventW(None, false, false, None) {
            Ok(ev) => {
                if client.SetEventHandle(ev).is_ok() {
                    Some(ev)
                } else {
                    let _ = CloseHandle(ev);
                    event_driven = false;
                    None
                }
            }
            Err(_) => {
                event_driven = false;
                None
            }
        }
    } else {
        None
    };

    let buffer_frames = client.GetBufferSize().unwrap_or(960) as usize;
    let latency_hns = client.GetStreamLatency().unwrap_or(default_period);
    let latency_ms = latency_hns as f64 / 10_000.0;
    let render: IAudioRenderClient = match client.GetService() {
        Ok(r) => r,
        Err(e) => {
            if let Some(ev) = event_handle {
                let _ = CloseHandle(ev);
            }
            CoTaskMemFree(Some(mix_ptr as _));
            let msg = format!("GetService IAudioRenderClient gagal: {e}");
            let _ = ready_tx.send(Err(msg.clone()));
            return Err(msg);
        }
    };
    CoTaskMemFree(Some(mix_ptr as _));

    // Ring buffer: ~250 ms at 48 kHz stereo
    let (producer, mut consumer) = RingBuffer::<f32>::new(48_000 * 2 / 4);
    let underrun_count = Arc::new(AtomicU64::new(0));
    let invalidated = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let fade_out = Arc::new(AtomicBool::new(false));

    let _ = ready_tx.send(Ok((
        actual_id,
        latency_ms,
        sr,
        producer,
        underrun_count.clone(),
        invalidated.clone(),
        stop.clone(),
        fade_out.clone(),
    )));

    // Enable MMCSS Pro Audio
    let mut task_idx = 0u32;
    let mmcss_handle = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_idx).ok();

    let mut sink_resampler = if sr != 48_000 {
        let params = SincInterpolationParameters {
            sinc_len: 96,
            f_cutoff: Some(0.95),
            interpolation: SincInterpolationType::Linear,
            oversampling_factor: 64,
            window: WindowFunction::BlackmanHarris2,
        };
        Async::<f32>::new_sinc(sr as f64 / 48_000.0, 1.1, &params, 512, 2, FixedAsync::Input).ok()
    } else {
        None
    };
    let mut resamp_in = vec![0.0_f32; 4096];
    let mut resamp_in_len = 0usize;
    let resamp_out_max_frames = sink_resampler
        .as_ref()
        .map(|r| r.output_frames_max())
        .unwrap_or(0);
    let mut resamp_out = vec![0.0_f32; resamp_out_max_frames * 2];
    let mut stereo_scratch = vec![0.0_f32; buffer_frames.max(2048) * 2];
    let mut fade_gain = 1.0_f32;

    let _ = unsafe { client.Start() };

    while !stop.load(Ordering::Relaxed) {
        if event_driven {
            if let Some(ev) = event_handle {
                let w = unsafe { WaitForSingleObject(ev, 200) };
                if w != WAIT_OBJECT_0 && stop.load(Ordering::Relaxed) {
                    break;
                }
            }
        } else {
            thread::sleep(Duration::from_millis(8));
        }

        let padding = match unsafe { client.GetCurrentPadding() } {
            Ok(p) => p as usize,
            Err(e) => {
                if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                    invalidated.store(true, Ordering::Relaxed);
                }
                break;
            }
        };

        let frames_avail = buffer_frames.saturating_sub(padding);
        if frames_avail == 0 {
            continue;
        }

        let out_ptr = match unsafe { render.GetBuffer(frames_avail as u32) } {
            Ok(p) => p,
            Err(e) => {
                if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                    invalidated.store(true, Ordering::Relaxed);
                }
                break;
            }
        };

        let needed_samples = frames_avail * 2;
        if stereo_scratch.len() < needed_samples {
            stereo_scratch.resize(needed_samples, 0.0);
        }

        if let Some(r) = &mut sink_resampler {
            fill_resampled_stereo(
                &mut consumer,
                r,
                &mut resamp_in,
                &mut resamp_in_len,
                &mut resamp_out,
                resamp_out_max_frames,
                &mut stereo_scratch[..needed_samples],
                &underrun_count,
            );
        } else {
            let got = pop_stereo_from_ring(&mut consumer, &mut stereo_scratch[..needed_samples]);
            if got < needed_samples {
                stereo_scratch[got..needed_samples].fill(0.0);
                if got > 0 {
                    underrun_count.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        if fade_out.load(Ordering::Relaxed) {
            let step: f32 = 1.0_f32 / (48.0_f32 * 10.0_f32).max(1.0_f32); // 10ms fade-out
            for frame in stereo_scratch[..needed_samples].chunks_exact_mut(2) {
                fade_gain = (fade_gain - step).max(0.0);
                frame[0] *= fade_gain;
                frame[1] *= fade_gain;
            }
        }

        unsafe {
            write_mix_buffer(
                out_ptr,
                &stereo_scratch[..needed_samples],
                frames_avail,
                ch,
                is_float,
            );

            if let Err(e) = render.ReleaseBuffer(frames_avail as u32, 0) {
                if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
                    invalidated.store(true, Ordering::Relaxed);
                }
                break;
            }
        }
    }

    unsafe {
        let _ = client.Stop();
        if let Some(h) = mmcss_handle {
            let _ = AvRevertMmThreadCharacteristics(h);
        }
        if let Some(ev) = event_handle {
            let _ = CloseHandle(ev);
        }
    }
    Ok(())
}

fn pop_stereo_from_ring(consumer: &mut Consumer<f32>, dst: &mut [f32]) -> usize {
    let avail = consumer.slots().min(dst.len());
    let aligned = avail - (avail % 2);
    if aligned == 0 {
        return 0;
    }
    if let Ok(chunk) = consumer.read_chunk(aligned) {
        let (s1, s2) = chunk.as_slices();
        let n1 = s1.len();
        dst[..n1].copy_from_slice(s1);
        dst[n1..aligned].copy_from_slice(s2);
        chunk.commit(aligned);
        aligned
    } else {
        0
    }
}

fn fill_resampled_stereo(
    consumer: &mut Consumer<f32>,
    resampler: &mut Async<f32>,
    in_buf: &mut [f32],
    in_len: &mut usize,
    out_buf: &mut [f32],
    out_max_frames: usize,
    dst: &mut [f32],
    underrun: &AtomicU64,
) {
    let mut written = 0usize;
    while written < dst.len() {
        let needed_frames = resampler.input_frames_next();
        let needed_samples = needed_frames * 2;
        if *in_len < needed_samples {
            let need_more = needed_samples - *in_len;
            let got = pop_stereo_from_ring(consumer, &mut in_buf[*in_len..*in_len + need_more]);
            *in_len += got;
            if *in_len < needed_samples {
                if written > 0 {
                    underrun.fetch_add(1, Ordering::Relaxed);
                }
                dst[written..].fill(0.0);
                break;
            }
        }
        if let (Ok(in_slice), Ok(mut out_slice)) = (
            InterleavedSlice::new(&in_buf[..needed_samples], 2, needed_frames),
            InterleavedSlice::new_mut(out_buf, 2, out_max_frames),
        ) {
            if let Ok((_, out_frames)) =
                resampler.process_into_buffer(&in_slice, &mut out_slice, None)
            {
                let produced = &out_buf[..out_frames * 2];
                let take = produced.len().min(dst.len() - written);
                dst[written..written + take].copy_from_slice(&produced[..take]);
                written += take;
            }
        }
        in_buf.copy_within(needed_samples..*in_len, 0);
        *in_len -= needed_samples;
    }
}

unsafe fn is_ieee_float_format(ptr: *const WAVEFORMATEX) -> bool {
    unsafe {
        let wf = &*ptr;
        if wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT {
            return true;
        }
        if wf.wFormatTag == WAVE_FORMAT_EXTENSIBLE {
            let ext = &*(ptr as *const WAVEFORMATEXTENSIBLE);
            let sub = std::ptr::addr_of!(ext.SubFormat).read_unaligned();
            return sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
        }
        wf.wFormatTag != WAVE_FORMAT_PCM && wf.wBitsPerSample == 32
    }
}

unsafe fn write_mix_buffer(
    out_ptr: *mut u8,
    stereo: &[f32],
    frames: usize,
    channels: usize,
    is_float: bool,
) {
    unsafe {
        if is_float {
            let dst = std::slice::from_raw_parts_mut(out_ptr as *mut f32, frames * channels);
            if channels == 2 {
                dst.copy_from_slice(&stereo[..frames * 2]);
            } else {
                for i in 0..frames {
                    let l = stereo[i * 2];
                    let r = stereo[i * 2 + 1];
                    let mono = (l + r) * 0.5;
                    for c in 0..channels {
                        dst[i * channels + c] = match c {
                            0 => l,
                            1 => r,
                            _ => mono * 0.25,
                        };
                    }
                }
            }
        } else {
            let dst = std::slice::from_raw_parts_mut(out_ptr as *mut i16, frames * channels);
            for i in 0..frames {
                let l = (stereo[i * 2].clamp(-1.0, 1.0) * 32767.0) as i16;
                let r = (stereo[i * 2 + 1].clamp(-1.0, 1.0) * 32767.0) as i16;
                for c in 0..channels {
                    dst[i * channels + c] = match c {
                        0 => l,
                        1 => r,
                        _ => 0,
                    };
                }
            }
        }
    }
}
