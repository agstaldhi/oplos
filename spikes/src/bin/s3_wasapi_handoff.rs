use std::time::Instant;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE_ACTIVE,
    eRender, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STGM_READ,
};
use windows::Win32::System::Threading::CreateEventW;

fn main() -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let collection = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let count = collection.GetCount()?;
        println!("Active render endpoints: {count}");

        for i in 0..count {
            let dev = collection.Item(i)?;
            let id = dev.GetId()?;
            let id_str = id.to_string().unwrap_or_default();
            let store = dev.OpenPropertyStore(STGM_READ)?;
            let prop = store.GetValue(&PKEY_Device_FriendlyName)?;
            let name = prop.to_string();

            let t0 = Instant::now();
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let mix_ptr = client.GetMixFormat()?;
            let mix = &*mix_ptr;
            let sr = mix.nSamplesPerSec;
            let ch = mix.nChannels;
            let bits = mix.wBitsPerSample;

            // Initialize shared event-driven with 20ms buffer (200_000 * 100ns)
            let hns_buffer = 200_000i64;
            let init_res = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                hns_buffer,
                0,
                mix_ptr,
                None,
            );
            let latency_hns = if init_res.is_ok() {
                let event = CreateEventW(None, false, false, None)?;
                let _ = client.SetEventHandle(event);
                let lat = client.GetStreamLatency().unwrap_or(0);
                let _ = windows::Win32::Foundation::CloseHandle(event);
                lat
            } else {
                0
            };
            let init_ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "  [{i}] {name} | id={id_str} | {sr}Hz {ch}ch {bits}b | init={init_ms:.1}ms | latency={:.2}ms | init_ok={}",
                latency_hns as f64 / 10_000.0,
                init_res.is_ok()
            );
        }
    }
    Ok(())
}
