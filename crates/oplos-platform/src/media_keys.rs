use std::sync::mpsc::Sender;
use std::thread;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, VK_MEDIA_NEXT_TRACK,
    VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, WM_HOTKEY,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKeyEvent {
    PlayPause,
    Next,
    Prev,
    Stop,
}

const ID_PLAY_PAUSE: i32 = 1001;
const ID_NEXT: i32 = 1002;
const ID_PREV: i32 = 1003;
const ID_STOP: i32 = 1004;

pub fn spawn_media_key_listener(tx: Sender<MediaKeyEvent>) {
    thread::Builder::new()
        .name("oplos-mediakeys".into())
        .spawn(move || unsafe {
            let none_mod = HOT_KEY_MODIFIERS(0);
            let _ = RegisterHotKey(None, ID_PLAY_PAUSE, none_mod, VK_MEDIA_PLAY_PAUSE.0 as u32);
            let _ = RegisterHotKey(None, ID_NEXT, none_mod, VK_MEDIA_NEXT_TRACK.0 as u32);
            let _ = RegisterHotKey(None, ID_PREV, none_mod, VK_MEDIA_PREV_TRACK.0 as u32);
            let _ = RegisterHotKey(None, ID_STOP, none_mod, VK_MEDIA_STOP.0 as u32);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, Some(HWND::default()), 0, 0).as_bool() {
                if msg.message == WM_HOTKEY {
                    let ev = match msg.wParam.0 as i32 {
                        ID_PLAY_PAUSE => Some(MediaKeyEvent::PlayPause),
                        ID_NEXT => Some(MediaKeyEvent::Next),
                        ID_PREV => Some(MediaKeyEvent::Prev),
                        ID_STOP => Some(MediaKeyEvent::Stop),
                        _ => None,
                    };
                    if let Some(e) = ev {
                        let _ = tx.send(e);
                    }
                }
            }

            let _ = UnregisterHotKey(None, ID_PLAY_PAUSE);
            let _ = UnregisterHotKey(None, ID_NEXT);
            let _ = UnregisterHotKey(None, ID_PREV);
            let _ = UnregisterHotKey(None, ID_STOP);
        })
        .ok();
}
