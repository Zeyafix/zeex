use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::GetSystemMetricsForDpi,
        WindowsAndMessaging::{
            DestroyIcon, GetSystemMetrics, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON,
            LR_DEFAULTCOLOR, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
            SendMessageW, WM_SETICON,
        },
    },
};
use windows::core::PCWSTR;

pub(super) const APP_ICON_RESOURCE_ID: u16 = 1;

fn icon_resource_name() -> PCWSTR {
    PCWSTR(usize::from(APP_ICON_RESOURCE_ID) as *const u16)
}

fn load_icon_sized(instance: HINSTANCE, cx: i32, cy: i32, shared: bool) -> HICON {
    let flags = if shared {
        LR_DEFAULTCOLOR | LR_SHARED
    } else {
        LR_DEFAULTCOLOR
    };
    unsafe {
        LoadImageW(
            Some(instance),
            icon_resource_name(),
            IMAGE_ICON,
            cx,
            cy,
            flags,
        )
        .map_or_else(|_| HICON::default(), |handle| HICON(handle.0))
    }
}

pub(super) fn load_app_icon_handle(size: i32) -> HICON {
    let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
        return HICON::default();
    };
    let clamped = size.clamp(16, 128);
    load_icon_sized(HINSTANCE(module.0), clamped, clamped, false)
}

pub(super) fn load_class_icons(instance: HINSTANCE) -> (HICON, HICON) {
    let (big_w, big_h, small_w, small_h) = unsafe {
        (
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
        )
    };
    let big = load_icon_sized(instance, big_w, big_h, true);
    let small = load_icon_sized(instance, small_w, small_h, true);
    (big, small)
}

pub(super) struct WindowIcons {
    big: HICON,
    small: HICON,
    dpi: u16,
}

impl WindowIcons {
    pub(super) fn new() -> Self {
        Self {
            big: HICON::default(),
            small: HICON::default(),
            dpi: 0,
        }
    }

    pub(super) fn apply(&mut self, hwnd: HWND, dpi: u16) {
        let clamped_dpi = dpi.max(1);
        if self.dpi == clamped_dpi && !self.big.is_invalid() && !self.small.is_invalid() {
            return;
        }
        let Ok(module) = (unsafe { GetModuleHandleW(None) }) else {
            return;
        };
        let instance = HINSTANCE(module.0);
        let dpi_u32 = u32::from(clamped_dpi);
        let (big_w, big_h, small_w, small_h) = unsafe {
            (
                GetSystemMetricsForDpi(SM_CXICON, dpi_u32),
                GetSystemMetricsForDpi(SM_CYICON, dpi_u32),
                GetSystemMetricsForDpi(SM_CXSMICON, dpi_u32),
                GetSystemMetricsForDpi(SM_CYSMICON, dpi_u32),
            )
        };
        let next_big = load_icon_sized(instance, big_w, big_h, false);
        let next_small = load_icon_sized(instance, small_w, small_h, false);

        if !next_big.is_invalid() {
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(usize::try_from(ICON_BIG).unwrap_or(1))),
                    Some(LPARAM(next_big.0 as isize)),
                );
            }
            let prev = std::mem::replace(&mut self.big, next_big);
            if !prev.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(prev);
                }
            }
        }
        if !next_small.is_invalid() {
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(usize::try_from(ICON_SMALL).unwrap_or(0))),
                    Some(LPARAM(next_small.0 as isize)),
                );
            }
            let prev = std::mem::replace(&mut self.small, next_small);
            if !prev.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(prev);
                }
            }
        }
        self.dpi = clamped_dpi;
    }
}

impl Drop for WindowIcons {
    fn drop(&mut self) {
        let prev_big = std::mem::take(&mut self.big);
        let prev_small = std::mem::take(&mut self.small);
        unsafe {
            if !prev_big.is_invalid() {
                let _ = DestroyIcon(prev_big);
            }
            if !prev_small.is_invalid() {
                let _ = DestroyIcon(prev_small);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows::Win32::{
        Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW},
        UI::WindowsAndMessaging::{GetIconInfo, ICONINFO},
    };

    fn icon_pixel_size(icon: HICON) -> Option<(i32, i32)> {
        let mut info = ICONINFO::default();
        unsafe {
            if GetIconInfo(icon, &raw mut info).is_err() {
                return None;
            }
            let mut bmp = BITMAP::default();
            let bitmap_handle = if info.hbmColor.is_invalid() {
                info.hbmMask
            } else {
                info.hbmColor
            };
            let ok = GetObjectW(
                bitmap_handle.into(),
                i32::try_from(size_of::<BITMAP>()).unwrap_or(0),
                Some((&raw mut bmp).cast()),
            ) != 0;
            if !info.hbmColor.is_invalid() {
                let _ = DeleteObject(info.hbmColor.into());
            }
            if !info.hbmMask.is_invalid() {
                let _ = DeleteObject(info.hbmMask.into());
            }
            if !ok {
                return None;
            }
            let height = if info.hbmColor.is_invalid() {
                bmp.bmHeight / 2
            } else {
                bmp.bmHeight
            };
            Some((bmp.bmWidth, height))
        }
    }

    #[test]
    fn canonical_windows_ico_contains_all_required_resolutions()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let ico_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("icons")
            .join("zeex.ico");
        let bytes = std::fs::read(&ico_path)?;
        assert!(bytes.len() >= 6);
        let count = usize::from(u16::from_le_bytes([
            *bytes.get(4).ok_or("missing count low")?,
            *bytes.get(5).ok_or("missing count high")?,
        ]));
        let mut sizes = Vec::with_capacity(count);
        for index in 0..count {
            let off = 6 + index * 16;
            let raw_w = *bytes.get(off).ok_or("missing width")?;
            let raw_h = *bytes.get(off + 1).ok_or("missing height")?;
            let width = if raw_w == 0 { 256 } else { u16::from(raw_w) };
            let height = if raw_h == 0 { 256 } else { u16::from(raw_h) };
            assert_eq!(width, height);
            sizes.push(width);
        }
        sizes.sort_unstable();
        assert_eq!(sizes, vec![16, 24, 32, 48, 64, 128, 256]);
        Ok(())
    }

    #[test]
    fn embedded_pe_icon_loads_crisp_handles_for_class_and_high_dpi_scales()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let module = unsafe { GetModuleHandleW(None)? };
        let instance = HINSTANCE(module.0);

        let (class_big, class_small) = load_class_icons(instance);
        assert!(!class_big.is_invalid());
        assert!(!class_small.is_invalid());

        let (expected_big_w, expected_big_h, expected_small_w, expected_small_h) = unsafe {
            (
                GetSystemMetrics(SM_CXICON),
                GetSystemMetrics(SM_CYICON),
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
            )
        };
        assert_eq!(
            icon_pixel_size(class_big),
            Some((expected_big_w, expected_big_h))
        );
        assert_eq!(
            icon_pixel_size(class_small),
            Some((expected_small_w, expected_small_h))
        );

        for (dpi, expected_small, expected_big) in
            [(96_u32, 16_i32, 32_i32), (144, 24, 48), (192, 32, 64)]
        {
            let small_w = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
            let small_h = unsafe { GetSystemMetricsForDpi(SM_CYSMICON, dpi) };
            let big_w = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
            let big_h = unsafe { GetSystemMetricsForDpi(SM_CYICON, dpi) };
            assert_eq!((small_w, small_h), (expected_small, expected_small));
            assert_eq!((big_w, big_h), (expected_big, expected_big));

            let small_icon = load_icon_sized(instance, small_w, small_h, false);
            let big_icon = load_icon_sized(instance, big_w, big_h, false);
            assert!(!small_icon.is_invalid());
            assert!(!big_icon.is_invalid());
            assert_eq!(
                icon_pixel_size(small_icon),
                Some((expected_small, expected_small))
            );
            assert_eq!(
                icon_pixel_size(big_icon),
                Some((expected_big, expected_big))
            );
            unsafe {
                let _ = DestroyIcon(small_icon);
                let _ = DestroyIcon(big_icon);
            }
        }
        Ok(())
    }
}
