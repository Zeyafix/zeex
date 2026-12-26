use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::{
    Foundation::HWND,
    System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
    UI::{
        Shell::{
            DragFinish, DragQueryFileW, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST,
            FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS, FileOpenDialog,
            FileSaveDialog, HDROP, IFileOpenDialog, IFileSaveDialog, IShellItem, SIGDN_FILESYSPATH,
            ShellExecuteW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, IDYES, MB_DEFBUTTON2, MB_ICONWARNING,
            MB_YESNO, MF_SEPARATOR, MF_STRING, MessageBoxW, SW_SHOWNORMAL, TPM_LEFTALIGN,
            TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenuEx,
        },
    },
};
use windows::core::{HSTRING, PCWSTR, w};

pub(super) enum MenuEntry {
    Item { id: u32, label: &'static str },
    Separator,
}

fn item_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        text.map(PathBuf::from)
    }
}

pub(super) fn pick_upload_files(owner: HWND) -> Option<Vec<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)
            .ok()?;
        dialog
            .SetTitle(&HSTRING::from("Upload files to phone"))
            .ok()?;
        dialog.Show(Some(owner)).ok()?;
        let results = dialog.GetResults().ok()?;
        let count = results.GetCount().ok()?;
        let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        for index in 0..count {
            if let Ok(item) = results.GetItemAt(index)
                && let Some(path) = item_path(&item)
            {
                out.push(path);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

pub(super) fn pick_upload_folder(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        dialog
            .SetTitle(&HSTRING::from("Upload folder to phone"))
            .ok()?;
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        item_path(&item)
    }
}

pub(super) fn pick_download_destination(
    owner: HWND,
    default_name: &str,
    folder: bool,
) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(options | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM)
            .ok()?;
        let title = if folder {
            "Download folder as ZIP"
        } else {
            "Download file from phone"
        };
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        let suggested = if folder {
            format!("{default_name}.zip")
        } else {
            default_name.to_owned()
        };
        dialog.SetFileName(&HSTRING::from(suggested)).ok()?;
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        item_path(&item)
    }
}

pub(super) fn read_dropped_paths(hdrop: HDROP) -> Vec<PathBuf> {
    unsafe {
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        let mut paths = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        for index in 0..count {
            let len = DragQueryFileW(hdrop, index, None);
            if len == 0 {
                continue;
            }
            let size = usize::try_from(len).unwrap_or(0).saturating_add(1);
            let mut buffer = vec![0_u16; size];
            let copied = DragQueryFileW(hdrop, index, Some(&mut buffer));
            if copied > 0
                && let Some(slice) = buffer.get(..usize::try_from(copied).unwrap_or(0))
            {
                paths.push(PathBuf::from(OsString::from_wide(slice)));
            }
        }
        DragFinish(hdrop);
        paths
    }
}

pub(super) fn show_context_menu(
    owner: HWND,
    screen_x: i32,
    screen_y: i32,
    entries: &[MenuEntry],
) -> Option<u32> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for entry in entries {
            match entry {
                MenuEntry::Item { id, label } => {
                    let wide = HSTRING::from(*label);
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        usize::try_from(*id).unwrap_or(0),
                        PCWSTR(wide.as_ptr()),
                    );
                }
                MenuEntry::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
            }
        }
        let chosen = TrackPopupMenuEx(
            menu,
            (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD).0,
            screen_x,
            screen_y,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        u32::try_from(chosen.0).ok().filter(|&id| id != 0)
    }
}

pub(super) fn confirm_destructive(owner: HWND, title: &str, body: &str) -> bool {
    unsafe {
        let caption = HSTRING::from(title);
        let message = HSTRING::from(body);
        MessageBoxW(
            Some(owner),
            &message,
            &caption,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

pub(super) fn open_external_file(owner: HWND, path: &Path, choose_app: bool) -> bool {
    if std::env::var_os("ZEEX_DISABLE_EXTERNAL_LAUNCH").is_some() {
        return true;
    }
    let result = unsafe {
        if choose_app {
            let args = HSTRING::from(format!("shell32.dll,OpenAs_RunDLL {}", path.display()));
            ShellExecuteW(
                Some(owner),
                w!("open"),
                w!("rundll32.exe"),
                &args,
                None,
                SW_SHOWNORMAL,
            )
        } else {
            let target = HSTRING::from(path.as_os_str());
            ShellExecuteW(Some(owner), w!("open"), &target, None, None, SW_SHOWNORMAL)
        }
    };
    (result.0 as isize) > 32
}
