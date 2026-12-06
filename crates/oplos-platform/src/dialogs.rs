use std::path::PathBuf;
use windows::core::{w, PCWSTR};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog, FOS_FORCEFILESYSTEM,
    FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};

pub fn pick_folder(title: &str) -> Option<PathBuf> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = dialog.SetTitle(PCWSTR(wide_title.as_ptr()));
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = p.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(p.0 as _));
            path
        })();
        if com {
            CoUninitialize();
        }
        res
    }
}

pub fn pick_open_m3u() -> Option<PathBuf> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                .ok()?;
            let spec = [COMDLG_FILTERSPEC {
                pszName: w!("Playlist M3U/M3U8"),
                pszSpec: w!("*.m3u;*.m3u8"),
            }];
            let _ = dialog.SetFileTypes(&spec);
            let _ = dialog.SetTitle(w!("Impor Playlist M3U/M3U8"));
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = p.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(p.0 as _));
            path
        })();
        if com {
            CoUninitialize();
        }
        res
    }
}

pub fn pick_save_m3u(default_name: &str) -> Option<PathBuf> {
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = (|| {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_OVERWRITEPROMPT)
                .ok()?;
            let spec = [COMDLG_FILTERSPEC {
                pszName: w!("Playlist M3U8"),
                pszSpec: w!("*.m3u8"),
            }];
            let _ = dialog.SetFileTypes(&spec);
            let _ = dialog.SetDefaultExtension(w!("m3u8"));
            let wide_name: Vec<u16> = default_name.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = dialog.SetFileName(PCWSTR(wide_name.as_ptr()));
            let _ = dialog.SetTitle(w!("Ekspor Playlist M3U8"));
            dialog.Show(None).ok()?;
            let item = dialog.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = p.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(p.0 as _));
            path
        })();
        if com {
            CoUninitialize();
        }
        res
    }
}
