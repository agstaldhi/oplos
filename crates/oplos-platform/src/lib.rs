pub mod clipboard;
pub mod dialogs;
pub mod media_keys;
pub mod tray;

pub use clipboard::read_clipboard_text;
pub use dialogs::{pick_folder, pick_open_m3u, pick_save_m3u};
pub use media_keys::{spawn_media_key_listener, MediaKeyEvent};
pub use tray::{TrayController, TrayEvent};

/// Lowers the calling background thread priority so gaming/audio threads stay responsive.
pub fn set_current_thread_below_normal() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}
