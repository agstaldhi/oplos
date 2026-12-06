use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use std::thread;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, PostMessageW, RegisterClassW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, CW_USEDEFAULT, HICON, HWND_MESSAGE, IDI_APPLICATION,
    MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, WM_APP,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 42;
const WM_TRAY_UPDATE_TIP: u32 = WM_APP + 43;
const WM_TRAY_QUIT: u32 = WM_APP + 44;

const CMD_SHOW: usize = 1;
const CMD_PLAY_PAUSE: usize = 2;
const CMD_NEXT: usize = 3;
const CMD_QUIT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    TogglePause,
    NextTrack,
    Quit,
}

static TRAY_TX: OnceLock<Sender<TrayEvent>> = OnceLock::new();
static TRAY_HWND: OnceLock<isize> = OnceLock::new();

pub struct TrayController;

impl TrayController {
    pub fn spawn(tx: Sender<TrayEvent>) -> Self {
        let _ = TRAY_TX.set(tx);
        thread::Builder::new()
            .name("oplos-tray".into())
            .spawn(|| unsafe {
                run_tray_loop();
            })
            .ok();
        Self
    }

    pub fn set_tooltip(&self, _text: &str) {
        if let Some(&hwnd_raw) = TRAY_HWND.get() {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as _)), WM_TRAY_UPDATE_TIP, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn shutdown(&self) {
        if let Some(&hwnd_raw) = TRAY_HWND.get() {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as _)), WM_TRAY_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

unsafe fn run_tray_loop() {
    let Ok(hinstance) = GetModuleHandleW(None) else { return };
    let class_name = w!("OplosTrayWindow");

    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    let _ = RegisterClassW(&wc);

    let Ok(hwnd) = CreateWindowExW(
        Default::default(),
        class_name,
        w!("Oplos Tray"),
        Default::default(),
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        0,
        0,
        Some(HWND_MESSAGE),
        None,
        Some(hinstance.into()),
        None,
    ) else {
        return;
    };
    let _ = TRAY_HWND.set(hwnd.0 as isize);

    let icon = LoadIconW(Some(hinstance.into()), windows::core::PCWSTR(1 as *const u16))
        .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or(HICON::default()));

    let mut nid = make_nid(hwnd, icon, "Oplos — Pemutar Musik");
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        if msg.message == WM_TRAY_UPDATE_TIP {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        } else if msg.message == WM_TRAY_QUIT {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            break;
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    nid.uFlags = NIF_ICON;
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
}

fn make_nid(hwnd: HWND, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    let utf16: Vec<u16> = tip.encode_utf16().take(127).collect();
    for (i, &c) in utf16.iter().enumerate() {
        nid.szTip[i] = c;
    }
    nid
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY_CALLBACK {
        let ev_code = (lparam.0 & 0xFFFF) as u32;
        if ev_code == WM_LBUTTONUP || ev_code == WM_LBUTTONDBLCLK {
            if let Some(tx) = TRAY_TX.get() {
                let _ = tx.send(TrayEvent::ShowWindow);
            }
        } else if ev_code == WM_RBUTTONUP {
            unsafe { show_context_menu(hwnd); }
        }
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe fn show_context_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, w!("Tampilkan Oplos"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_PLAY_PAUSE, w!("Putar / Jeda"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_NEXT, w!("Lagu Berikutnya"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Keluar"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);

        if let Some(tx) = TRAY_TX.get() {
            match cmd.0 as usize {
                CMD_SHOW => {
                    let _ = tx.send(TrayEvent::ShowWindow);
                }
                CMD_PLAY_PAUSE => {
                    let _ = tx.send(TrayEvent::TogglePause);
                }
                CMD_NEXT => {
                    let _ = tx.send(TrayEvent::NextTrack);
                }
                CMD_QUIT => {
                    let _ = tx.send(TrayEvent::Quit);
                }
                _ => {}
            }
        }
    }
}
