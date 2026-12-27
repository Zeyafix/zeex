use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use windows::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, RGBQUAD,
    },
    Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
    UI::{
        Shell::{
            ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_NOTRUNCATE, ASSOCSTR_EXECUTABLE,
            ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW, ExtractIconExW, SHFILEINFOW, SHGFI_ICON,
            SHGFI_LARGEICON, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
        },
        WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO},
    },
};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use zeex_ui::{NO_EXTENSION_KEY, SavedFileHandler, file_type_key, file_viewer_kind};

use super::App;
use super::icon::load_app_icon_handle;

pub(super) const DEFAULT_APP_ICON_CACHE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHED_APP_ICONS: usize = 64;
const ZEEX_APP_ICON_PX: i32 = 48;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum AppIconKey {
    ZeexApp,
    ShellExtension(String),
}

#[derive(Debug, Clone)]
pub(super) struct AppIconBitmap {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bgra_bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedAppIcon {
    pub(super) bitmap: Option<AppIconBitmap>,
    pub(super) friendly_name: Option<String>,
}

struct StoredAppIcon {
    value: ResolvedAppIcon,
    byte_size: usize,
    tick: u64,
}

struct WorkerOutcome {
    key: AppIconKey,
    resolved: ResolvedAppIcon,
}

pub(super) fn extension_icon_key(name: &str) -> Option<AppIconKey> {
    let key = file_type_key(name);
    (key != NO_EXTENSION_KEY && key.starts_with('.')).then_some(AppIconKey::ShellExtension(key))
}

pub(super) fn resolve_row_icon_key(
    file_name: &str,
    saved: Option<&SavedFileHandler>,
) -> Option<AppIconKey> {
    match saved {
        Some(SavedFileHandler::ZeexTextEditor) => Some(AppIconKey::ZeexApp),
        Some(SavedFileHandler::ExternalApp { .. }) => extension_icon_key(file_name),
        None => {
            if file_viewer_kind(file_name).is_some() {
                Some(AppIconKey::ZeexApp)
            } else {
                extension_icon_key(file_name)
            }
        }
    }
}

pub(super) struct WinAppIconCache {
    max_bytes: usize,
    max_entries: usize,
    used_bytes: usize,
    next_tick: u64,
    entries: HashMap<AppIconKey, StoredAppIcon>,
    usage_by_tick: BTreeMap<u64, AppIconKey>,
    in_flight: HashSet<AppIconKey>,
    tx: Option<Sender<AppIconKey>>,
    rx: Receiver<WorkerOutcome>,
}

impl Default for WinAppIconCache {
    fn default() -> Self {
        Self::new(DEFAULT_APP_ICON_CACHE_BYTES, MAX_CACHED_APP_ICONS)
    }
}

impl WinAppIconCache {
    pub(super) fn new(max_bytes: usize, max_entries: usize) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<AppIconKey>();
        let (res_tx, res_rx) = mpsc::channel::<WorkerOutcome>();
        let _ = thread::Builder::new()
            .name("zeex-app-icons".into())
            .spawn(move || run_icon_worker(&req_rx, &res_tx));
        Self {
            max_bytes: max_bytes.max(1024),
            max_entries: max_entries.max(4),
            used_bytes: 0,
            next_tick: 0,
            entries: HashMap::new(),
            usage_by_tick: BTreeMap::new(),
            in_flight: HashSet::new(),
            tx: Some(req_tx),
            rx: res_rx,
        }
    }

    pub(super) fn request(&mut self, key: AppIconKey) {
        if self.entries.contains_key(&key) || self.in_flight.contains(&key) {
            return;
        }
        if let Some(tx) = &self.tx
            && tx.send(key.clone()).is_ok()
        {
            self.in_flight.insert(key);
        }
    }

    pub(super) fn get(&self, key: &AppIconKey) -> Option<&AppIconBitmap> {
        self.entries
            .get(key)
            .and_then(|stored| stored.value.bitmap.as_ref())
    }

    pub(super) fn friendly_name(&self, key: &AppIconKey) -> Option<&str> {
        self.entries
            .get(key)
            .and_then(|stored| stored.value.friendly_name.as_deref())
    }

    #[cfg(test)]
    pub(super) fn is_known(&self, key: &AppIconKey) -> bool {
        self.entries.contains_key(key)
    }

    pub(super) fn poll_completed(&mut self) -> bool {
        let mut updated = false;
        while let Ok(outcome) = self.rx.try_recv() {
            self.in_flight.remove(&outcome.key);
            self.insert(outcome.key, outcome.resolved);
            updated = true;
        }
        updated
    }

    fn insert(&mut self, key: AppIconKey, resolved: ResolvedAppIcon) {
        let byte_size = resolved
            .bitmap
            .as_ref()
            .map_or(0, |bmp| bmp.bgra_bytes.len());
        if byte_size > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.usage_by_tick.remove(&prev.tick);
            self.used_bytes = self.used_bytes.saturating_sub(prev.byte_size);
        }
        while self.entries.len() >= self.max_entries
            || self.used_bytes.saturating_add(byte_size) > self.max_bytes
        {
            let Some((_, oldest)) = self.usage_by_tick.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.byte_size);
            }
        }
        self.next_tick = self.next_tick.saturating_add(1);
        let tick = self.next_tick;
        self.usage_by_tick.insert(tick, key.clone());
        self.entries.insert(
            key,
            StoredAppIcon {
                value: resolved,
                byte_size,
                tick,
            },
        );
        self.used_bytes = self.used_bytes.saturating_add(byte_size);
    }
}

impl Drop for WinAppIconCache {
    fn drop(&mut self) {
        self.tx = None;
    }
}

impl App {
    pub(super) fn schedule_visible_app_icons(&mut self) {
        let visible = self.layout_config().metrics().visible_rows.max(1);
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        if folder.total == 0 {
            return;
        }
        let end = self
            .first_visible
            .saturating_add(visible)
            .saturating_add(4)
            .min(folder.total);
        let mut keys = Vec::new();
        for index in self.first_visible..end {
            let Some(row) = folder.row_at(index) else {
                continue;
            };
            if row.folder {
                continue;
            }
            let saved = self.editors.saved_handler_for(&row.name);
            if let Some(key) = resolve_row_icon_key(&row.name, saved.as_ref()) {
                keys.push(key);
            }
        }
        for key in keys {
            self.handler_icons.request(key);
        }
    }
}

fn run_icon_worker(req_rx: &Receiver<AppIconKey>, res_tx: &Sender<WorkerOutcome>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    while let Ok(key) = req_rx.recv() {
        let resolved = resolve_icon_on_worker(&key);
        if res_tx.send(WorkerOutcome { key, resolved }).is_err() {
            break;
        }
    }
    unsafe {
        CoUninitialize();
    }
}

fn resolve_icon_on_worker(key: &AppIconKey) -> ResolvedAppIcon {
    match key {
        AppIconKey::ZeexApp => {
            let hicon = load_app_icon_handle(ZEEX_APP_ICON_PX);
            let bitmap = extract_and_destroy_icon(hicon);
            ResolvedAppIcon {
                bitmap,
                friendly_name: Some("ZeEx".to_owned()),
            }
        }
        AppIconKey::ShellExtension(ext) => resolve_shell_extension(ext),
    }
}

fn is_generic_windows_host(path_or_name: &str) -> bool {
    let lower = path_or_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    let file_name = Path::new(&lower)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&lower);
    matches!(
        file_name,
        "openwith.exe"
            | "rundll32.exe"
            | "shell32.dll"
            | "applicationframehost.exe"
            | "dllhost.exe"
            | "svchost.exe"
            | "unknown application"
    )
}

fn query_assoc_string(ext: &str, kind: windows::Win32::UI::Shell::ASSOCSTR) -> Option<String> {
    let ext_h = HSTRING::from(ext);
    let flags = ASSOCF_INIT_IGNOREUNKNOWN | ASSOCF_NOTRUNCATE;
    let mut len = 0_u32;
    let first = unsafe {
        AssocQueryStringW(
            flags,
            kind,
            PCWSTR(ext_h.as_ptr()),
            PCWSTR::null(),
            None,
            &raw mut len,
        )
    };
    if first.is_err() || len <= 1 || len > 1024 {
        return None;
    }
    let mut buf = vec![0_u16; usize::try_from(len).unwrap_or(0)];
    let second = unsafe {
        AssocQueryStringW(
            flags,
            kind,
            PCWSTR(ext_h.as_ptr()),
            PCWSTR::null(),
            Some(PWSTR(buf.as_mut_ptr())),
            &raw mut len,
        )
    };
    if second.is_err() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(buf.get(..end).unwrap_or_default())
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

fn resolve_shell_extension(ext: &str) -> ResolvedAppIcon {
    let friendly = query_assoc_string(ext, ASSOCSTR_FRIENDLYAPPNAME)
        .filter(|name| !is_generic_windows_host(name));
    let executable = query_assoc_string(ext, ASSOCSTR_EXECUTABLE);
    let valid_exe = executable
        .as_deref()
        .filter(|exe| !is_generic_windows_host(exe) && Path::new(exe).is_file());

    if friendly.is_none() && valid_exe.is_none() {
        return ResolvedAppIcon {
            bitmap: None,
            friendly_name: None,
        };
    }

    let exe_bitmap = valid_exe.and_then(|exe_path| {
        let exe_h = HSTRING::from(exe_path);
        let mut large = HICON::default();
        let count =
            unsafe { ExtractIconExW(PCWSTR(exe_h.as_ptr()), 0, Some(&raw mut large), None, 1) };
        if count > 0 && !large.is_invalid() {
            extract_and_destroy_icon(large)
        } else {
            None
        }
    });

    let bitmap = exe_bitmap.or_else(|| {
        let dummy = HSTRING::from(format!("zeex_probe{ext}"));
        let mut info = SHFILEINFOW::default();
        let size = u32::try_from(size_of::<SHFILEINFOW>()).unwrap_or(0);
        let result = unsafe {
            SHGetFileInfoW(
                PCWSTR(dummy.as_ptr()),
                FILE_ATTRIBUTE_NORMAL,
                Some(&raw mut info),
                size,
                SHGFI_USEFILEATTRIBUTES | SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        if result != 0 && !info.hIcon.is_invalid() {
            extract_and_destroy_icon(info.hIcon)
        } else {
            None
        }
    });

    ResolvedAppIcon {
        bitmap,
        friendly_name: friendly,
    }
}

fn extract_and_destroy_icon(hicon: HICON) -> Option<AppIconBitmap> {
    if hicon.is_invalid() {
        return None;
    }
    let bitmap = hicon_to_premultiplied_bgra(hicon);
    unsafe {
        let _ = DestroyIcon(hicon);
    }
    bitmap
}

fn hicon_to_premultiplied_bgra(hicon: HICON) -> Option<AppIconBitmap> {
    let mut info = ICONINFO::default();
    unsafe {
        if GetIconInfo(hicon, &raw mut info).is_err() {
            return None;
        }
    }
    let result = read_icon_bitmaps(&info);
    unsafe {
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
    }
    result
}

fn read_icon_bitmaps(info: &ICONINFO) -> Option<AppIconBitmap> {
    if info.hbmColor.is_invalid() {
        return None;
    }
    let mut bmp = BITMAP::default();
    let ok = unsafe {
        GetObjectW(
            info.hbmColor.into(),
            i32::try_from(size_of::<BITMAP>()).unwrap_or(0),
            Some((&raw mut bmp).cast()),
        ) != 0
    };
    if !ok || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 || bmp.bmWidth > 256 || bmp.bmHeight > 256 {
        return None;
    }
    let width = u32::try_from(bmp.bmWidth).ok()?;
    let height = u32::try_from(bmp.bmHeight).ok()?;
    let byte_len = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    let mut bgra = vec![0_u8; byte_len];
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
            biWidth: bmp.bmWidth,
            biHeight: -bmp.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default()],
    };
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    let rows = unsafe {
        GetDIBits(
            dc,
            info.hbmColor,
            0,
            height,
            Some(bgra.as_mut_ptr().cast()),
            &raw mut bmi,
            DIB_RGB_COLORS,
        )
    };
    let has_alpha = bgra.as_chunks::<4>().0.iter().any(|&[_, _, _, a]| a > 0);
    if rows > 0 && !has_alpha && !info.hbmMask.is_invalid() {
        let mut mask = vec![0_u8; byte_len];
        let mask_rows = unsafe {
            GetDIBits(
                dc,
                info.hbmMask,
                0,
                height,
                Some(mask.as_mut_ptr().cast()),
                &raw mut bmi,
                DIB_RGB_COLORS,
            )
        };
        if mask_rows > 0 {
            for (px, &[m0, _, _, _]) in bgra
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(mask.as_chunks::<4>().0)
            {
                px[3] = if m0 == 0 { 255 } else { 0 };
            }
        }
    }
    unsafe {
        let _ = DeleteDC(dc);
    }
    if rows <= 0 {
        return None;
    }
    for [b, g, r, a] in bgra.as_chunks_mut::<4>().0 {
        let alpha = u16::from(*a);
        *b = u8::try_from((u16::from(*b) * alpha + 127) / 255).unwrap_or(0);
        *g = u8::try_from((u16::from(*g) * alpha + 127) / 255).unwrap_or(0);
        *r = u8::try_from((u16::from(*r) * alpha + 127) / 255).unwrap_or(0);
    }
    Some(AppIconBitmap {
        width,
        height,
        bgra_bytes: bgra,
    })
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use zeex_ui::SavedFileHandler;

    use super::{AppIconKey, WinAppIconCache, resolve_row_icon_key};

    #[test]
    fn row_icon_resolution_honors_saved_overrides_builtin_viewers_and_reset() {
        assert_eq!(
            resolve_row_icon_key("notes.txt", None),
            Some(AppIconKey::ZeexApp)
        );
        assert_eq!(
            resolve_row_icon_key("photo.jpg", None),
            Some(AppIconKey::ZeexApp)
        );
        assert_eq!(
            resolve_row_icon_key("handbook.pdf", None),
            Some(AppIconKey::ShellExtension(".pdf".into()))
        );
        assert_eq!(resolve_row_icon_key("README", None), None);

        let always_zeex = SavedFileHandler::ZeexTextEditor;
        assert_eq!(
            resolve_row_icon_key("handbook.pdf", Some(&always_zeex)),
            Some(AppIconKey::ZeexApp)
        );
        let always_ext = SavedFileHandler::ExternalApp {
            handler_id: "windows_default".into(),
            display_name: "Windows default app".into(),
        };
        assert_eq!(
            resolve_row_icon_key("notes.txt", Some(&always_ext)),
            Some(AppIconKey::ShellExtension(".txt".into()))
        );
    }

    #[test]
    fn async_cache_loads_zeex_icon_handles_unregistered_extensions_and_enforces_bounds() {
        let mut cache = WinAppIconCache::new(4 * 1024 * 1024, 4);
        let unknown = AppIconKey::ShellExtension(".zeex_unregistered_ext_9941".into());
        cache.request(AppIconKey::ZeexApp);
        cache.request(unknown.clone());

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let _ = cache.poll_completed();
            if cache.is_known(&AppIconKey::ZeexApp) && cache.is_known(&unknown) {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }

        let zeex = cache.get(&AppIconKey::ZeexApp);
        assert!(zeex.is_some());
        if let Some(bmp) = zeex {
            assert!(bmp.width >= 16 && bmp.height >= 16);
            assert!(bmp.bgra_bytes.iter().any(|&b| b > 0));
        }
        assert!(cache.is_known(&unknown));
        assert!(cache.get(&unknown).is_none());
    }
}
