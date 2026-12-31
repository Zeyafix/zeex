use std::collections::{BTreeMap, HashMap};
use std::ptr;
use std::time::Instant;

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CreateCompatibleDC, CreateDIBSection,
        CreateEllipticRgn, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
        FillRect, HDC, MapWindowPoints, PAINTSTRUCT, SelectObject, SetWindowRgn,
    },
    UI::WindowsAndMessaging::{DefWindowProcW, RegisterClassW, WM_ERASEBKGND, WM_PAINT, WNDCLASSW},
};
use windows::core::{Error, HSTRING, PCWSTR, Result};
use zeex_core::TabId;
use zeex_ui::{
    DEFAULT_TAB_PREVIEW_CACHE_MAX_BYTES, MAX_TAB_PREVIEW_HEIGHT, MAX_TAB_PREVIEW_WIDTH,
    TAB_PREVIEW_ASPECT_DEN, TAB_PREVIEW_ASPECT_NUM, TabTile,
};

use super::theme::bgr;
use super::{bounds, theme};

pub(super) const TAB_TRANSITION_CLASS: &str = "ZeExTabTransition";
pub(super) const TAB_TRANSITION_MS: u128 = 190;
pub(super) const TAB_TRANSITION_CORNER_RADIUS_DIP: f32 = 10.0;

#[derive(Debug, Clone)]
pub(super) struct TabTransitionPreviewState {
    pub(super) image: TabPreviewImage,
    pub(super) center_aligned: bool,
    pub(super) corner_radius_dip: f32,
}

pub(super) struct TabOverviewTransition {
    pub(super) started_at: Instant,
    pub(super) from_rect: RECT,
    pub(super) to_rect: RECT,
    pub(super) expanding: bool,
}

impl TabOverviewTransition {
    pub(super) fn progress_permille(&self) -> i32 {
        ease_out_cubic_permille(self.started_at.elapsed().as_millis(), TAB_TRANSITION_MS)
    }

    pub(super) fn interpolated_rect_at(&self, permille: i32) -> RECT {
        let clamped = permille.clamp(0, 1000);
        RECT {
            left: lerp_i32(self.from_rect.left, self.to_rect.left, clamped),
            top: lerp_i32(self.from_rect.top, self.to_rect.top, clamped),
            right: lerp_i32(self.from_rect.right, self.to_rect.right, clamped),
            bottom: lerp_i32(self.from_rect.bottom, self.to_rect.bottom, clamped),
        }
    }

    pub(super) fn interpolated_rect(&self) -> RECT {
        self.interpolated_rect_at(self.progress_permille())
    }

    pub(super) fn corner_radius_dip_at(&self, permille: i32) -> f32 {
        let t = f32::from(u16::try_from(permille.clamp(0, 1000)).unwrap_or(1000)) / 1000.0;
        if self.expanding {
            TAB_TRANSITION_CORNER_RADIUS_DIP * (1.0 - t)
        } else {
            TAB_TRANSITION_CORNER_RADIUS_DIP * t
        }
    }

    pub(super) fn corner_radius_dip(&self) -> f32 {
        self.corner_radius_dip_at(self.progress_permille())
    }
}

pub(super) fn register_tab_transition_class(instance: HINSTANCE) -> Result<()> {
    let name = HSTRING::from(TAB_TRANSITION_CLASS);
    let class = WNDCLASSW {
        lpfnWndProc: Some(tab_transition_procedure),
        hInstance: instance,
        lpszClassName: PCWSTR(name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        if RegisterClassW(&raw const class) == 0 {
            let err = Error::from_thread();
            if err.code().0 != -2_147_023_486_i32 {
                return Err(err);
            }
        }
    }
    Ok(())
}

extern "system" fn tab_transition_procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_PAINT {
        let chrome = theme::current_chrome();
        let preview = theme::current_tab_transition_preview();
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        theme::with_renderer(|drawing| {
            drawing.render_tab_transition(hdc, &rect, chrome.dpi, chrome.palette, preview.as_ref())
        });
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

fn lerp_i32(from: i32, to: i32, permille: i32) -> i32 {
    from + (to - from) * permille / 1000
}

fn ease_out_cubic_permille(elapsed_ms: u128, duration_ms: u128) -> i32 {
    if duration_ms == 0 || elapsed_ms >= duration_ms {
        return 1000;
    }
    let ratio = u32::try_from(elapsed_ms.saturating_mul(1000) / duration_ms).unwrap_or(1000);
    let inv = 1000_u64.saturating_sub(u64::from(ratio.min(1000)));
    let inv_cubed = inv.saturating_mul(inv).saturating_mul(inv) / 1_000_000;
    i32::try_from(1000_u64.saturating_sub(inv_cubed)).unwrap_or(1000)
}

pub(super) fn child_rect_in_root(child: HWND, root: HWND) -> Option<RECT> {
    let mut rect = bounds(child);
    if rect.right <= rect.left || rect.bottom <= rect.top {
        return None;
    }
    let mut pts = [
        POINT {
            x: rect.left,
            y: rect.top,
        },
        POINT {
            x: rect.right,
            y: rect.bottom,
        },
    ];
    unsafe {
        let _ = MapWindowPoints(Some(child), Some(root), &mut pts);
    }
    rect.left = pts[0].x;
    rect.top = pts[0].y;
    rect.right = pts[1].x;
    rect.bottom = pts[1].y;
    Some(rect)
}

pub(super) fn set_elliptic_close_region(close: HWND, size: i32) {
    unsafe {
        let rgn = CreateEllipticRgn(0, 0, size + 1, size + 1);
        if !rgn.is_invalid() {
            let _ = SetWindowRgn(close, Some(rgn), true);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TabPreviewImage {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bgra: Vec<u8>,
}

impl TabPreviewImage {
    #[must_use]
    pub(super) const fn byte_len(&self) -> usize {
        self.bgra.len()
    }
}

#[derive(Clone)]
pub(super) struct TabTileRenderSlot {
    pub(super) tile: TabTile,
    pub(super) preview: Option<TabPreviewImage>,
}

struct CachedPreviewEntry {
    stamp: String,
    image: TabPreviewImage,
    last_used_tick: u64,
}

pub(super) struct TabPreviewCache {
    max_bytes: usize,
    used_bytes: usize,
    next_tick: u64,
    evictions: u64,
    entries: HashMap<TabId, CachedPreviewEntry>,
    lru_by_tick: BTreeMap<u64, TabId>,
}

impl Default for TabPreviewCache {
    fn default() -> Self {
        Self::with_max_bytes(DEFAULT_TAB_PREVIEW_CACHE_MAX_BYTES)
    }
}

impl TabPreviewCache {
    #[must_use]
    pub(super) fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: 0,
            next_tick: 0,
            evictions: 0,
            entries: HashMap::new(),
            lru_by_tick: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(super) const fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    #[cfg(test)]
    #[must_use]
    pub(super) const fn evictions(&self) -> u64 {
        self.evictions
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn insert(&mut self, tab_id: TabId, stamp: String, image: TabPreviewImage) -> bool {
        let bytes = image.byte_len();
        if stamp.is_empty() || bytes == 0 || bytes > self.max_bytes {
            return false;
        }
        self.forget(&tab_id);
        while self.used_bytes.saturating_add(bytes) > self.max_bytes {
            let Some((_, oldest_id)) = self.lru_by_tick.pop_first() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_id) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.image.byte_len());
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        if self.used_bytes.saturating_add(bytes) > self.max_bytes {
            return false;
        }
        self.next_tick = self.next_tick.saturating_add(1);
        let tick = self.next_tick;
        self.lru_by_tick.insert(tick, tab_id.clone());
        self.entries.insert(
            tab_id,
            CachedPreviewEntry {
                stamp,
                image,
                last_used_tick: tick,
            },
        );
        self.used_bytes = self.used_bytes.saturating_add(bytes);
        true
    }

    #[must_use]
    pub(super) fn peek(&self, tab_id: &TabId, expected_stamp: &str) -> Option<&TabPreviewImage> {
        if expected_stamp.is_empty() {
            return None;
        }
        let entry = self.entries.get(tab_id)?;
        (entry.stamp == expected_stamp).then_some(&entry.image)
    }

    pub(super) fn get(&mut self, tab_id: &TabId, expected_stamp: &str) -> Option<&TabPreviewImage> {
        if expected_stamp.is_empty() {
            return None;
        }
        let matches = self
            .entries
            .get(tab_id)
            .is_some_and(|entry| entry.stamp == expected_stamp);
        if !matches {
            self.forget(tab_id);
            return None;
        }
        self.next_tick = self.next_tick.saturating_add(1);
        let tick = self.next_tick;
        if let Some(entry) = self.entries.get_mut(tab_id) {
            self.lru_by_tick.remove(&entry.last_used_tick);
            entry.last_used_tick = tick;
            self.lru_by_tick.insert(tick, tab_id.clone());
        }
        self.entries.get(tab_id).map(|entry| &entry.image)
    }

    pub(super) fn forget(&mut self, tab_id: &TabId) {
        if let Some(removed) = self.entries.remove(tab_id) {
            self.lru_by_tick.remove(&removed.last_used_tick);
            self.used_bytes = self.used_bytes.saturating_sub(removed.image.byte_len());
        }
    }

    pub(super) fn reconcile(&mut self, live_tabs: &[TabTile]) {
        let live_map: HashMap<&TabId, &str> = live_tabs
            .iter()
            .map(|tab| (&tab.id, tab.preview_stamp.as_str()))
            .collect();
        let stale: Vec<TabId> = self
            .entries
            .iter()
            .filter_map(|(id, entry)| {
                let keep = live_map
                    .get(id)
                    .is_some_and(|&stamp| !stamp.is_empty() && stamp == entry.stamp);
                (!keep).then(|| id.clone())
            })
            .collect();
        for id in stale {
            self.forget(&id);
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.lru_by_tick.clear();
        self.used_bytes = 0;
    }
}

pub(super) fn portrait_target_dimensions(src_w: u32, src_h: u32) -> Option<(u32, u32)> {
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let width = src_w.clamp(1, MAX_TAB_PREVIEW_WIDTH);
    let height = width
        .saturating_mul(TAB_PREVIEW_ASPECT_DEN)
        .checked_div(TAB_PREVIEW_ASPECT_NUM)
        .unwrap_or(MAX_TAB_PREVIEW_HEIGHT)
        .clamp(1, MAX_TAB_PREVIEW_HEIGHT);
    Some((width, height))
}

fn sample_bgra(
    src_bgra: &[u8],
    src_width: usize,
    src_height: usize,
    sx: usize,
    sy: usize,
    fallback: [u8; 3],
) -> [u32; 3] {
    if sy < src_height && sx < src_width {
        let off = (sy * src_width + sx) * 4;
        if let Some(&[b, g, r]) = src_bgra.get(off..off + 3) {
            return [u32::from(b), u32::from(g), u32::from(r)];
        }
    }
    [
        u32::from(fallback[0]),
        u32::from(fallback[1]),
        u32::from(fallback[2]),
    ]
}

pub(super) fn downsample_portrait_bgra(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    surface_rgb: u32,
    center_crop: bool,
) -> Option<TabPreviewImage> {
    let (dst_w, dst_h) = portrait_target_dimensions(src_w, src_h)?;
    let src_width = usize::try_from(src_w).ok()?;
    let src_height = usize::try_from(src_h).ok()?;
    let expected_src = src_width.checked_mul(src_height)?.checked_mul(4)?;
    if src_bgra.len() < expected_src {
        return None;
    }
    let dst_width = usize::try_from(dst_w).ok()?;
    let dst_height = usize::try_from(dst_h).ok()?;
    let out_len = dst_width.checked_mul(dst_height)?.checked_mul(4)?;
    let [_, bg_r, bg_g, bg_b] = surface_rgb.to_be_bytes();
    let fallback = [bg_b, bg_g, bg_r];
    let mut out = vec![0_u8; out_len];

    let aspect_w = src_h
        .saturating_mul(TAB_PREVIEW_ASPECT_NUM)
        .checked_div(TAB_PREVIEW_ASPECT_DEN)
        .unwrap_or(src_w);
    let crop_w = src_w.min(aspect_w).max(1);
    let aspect_h = crop_w
        .saturating_mul(TAB_PREVIEW_ASPECT_DEN)
        .checked_div(TAB_PREVIEW_ASPECT_NUM)
        .unwrap_or(src_h);
    let crop_h = src_h.min(aspect_h).max(1);
    let origin_x = if center_crop {
        usize::try_from(src_w.saturating_sub(crop_w) / 2).unwrap_or(0)
    } else {
        0
    };
    let origin_y = if center_crop {
        usize::try_from(src_h.saturating_sub(crop_h) / 2).unwrap_or(0)
    } else {
        0
    };
    let crop_width = usize::try_from(crop_w).unwrap_or(1);
    let crop_height = usize::try_from(crop_h).unwrap_or(1);

    for dy in 0..dst_height {
        let sy0 = origin_y + (dy.saturating_mul(crop_height)) / dst_height;
        let sy1 = (origin_y + ((dy + 1).saturating_mul(crop_height)) / dst_height)
            .saturating_sub(1)
            .max(sy0);
        for dx in 0..dst_width {
            let sx0 = origin_x + (dx.saturating_mul(crop_width)) / dst_width;
            let sx1 = (origin_x + ((dx + 1).saturating_mul(crop_width)) / dst_width)
                .saturating_sub(1)
                .max(sx0);
            let p00 = sample_bgra(src_bgra, src_width, src_height, sx0, sy0, fallback);
            let p10 = sample_bgra(src_bgra, src_width, src_height, sx1, sy0, fallback);
            let p01 = sample_bgra(src_bgra, src_width, src_height, sx0, sy1, fallback);
            let p11 = sample_bgra(src_bgra, src_width, src_height, sx1, sy1, fallback);
            let b = u8::try_from((p00[0] + p10[0] + p01[0] + p11[0] + 2) / 4).unwrap_or(bg_b);
            let g = u8::try_from((p00[1] + p10[1] + p01[1] + p11[1] + 2) / 4).unwrap_or(bg_g);
            let r = u8::try_from((p00[2] + p10[2] + p01[2] + p11[2] + 2) / 4).unwrap_or(bg_r);
            let dst_off = (dy * dst_width + dx) * 4;
            if let Some(target) = out.get_mut(dst_off..dst_off + 4) {
                target.copy_from_slice(&[b, g, r, 255]);
            }
        }
    }

    Some(TabPreviewImage {
        width: dst_w,
        height: dst_h,
        bgra: out,
    })
}

pub(super) fn capture_with_dc(
    src_w: i32,
    src_h: i32,
    surface_rgb: u32,
    center_crop: bool,
    paint: impl FnOnce(HDC, RECT),
) -> Option<TabPreviewImage> {
    if src_w <= 0 || src_h <= 0 {
        return None;
    }
    let width_u = u32::try_from(src_w).ok()?;
    let height_u = u32::try_from(src_h).ok()?;
    let byte_len = usize::try_from(width_u)
        .ok()?
        .checked_mul(usize::try_from(height_u).ok()?)?
        .checked_mul(4)?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).ok()?,
            biWidth: src_w,
            biHeight: -src_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits_ptr: *mut core::ffi::c_void = ptr::null_mut();
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return None;
        }
        let dib = CreateDIBSection(
            Some(mem_dc),
            &raw const info,
            DIB_RGB_COLORS,
            &raw mut bits_ptr,
            None,
            0,
        );
        let Ok(bitmap) = dib else {
            let _ = DeleteDC(mem_dc);
            return None;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem_dc);
            return None;
        }
        let old = SelectObject(mem_dc, bitmap.into());
        let rect = RECT {
            left: 0,
            top: 0,
            right: src_w,
            bottom: src_h,
        };
        let brush = CreateSolidBrush(bgr(surface_rgb));
        let _ = FillRect(mem_dc, &raw const rect, brush);
        let _ = DeleteObject(brush.into());

        paint(mem_dc, rect);

        let src_slice = core::slice::from_raw_parts(bits_ptr.cast::<u8>(), byte_len);
        let result =
            downsample_portrait_bgra(src_slice, width_u, height_u, surface_rgb, center_crop);

        SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeex_core::{TabActiveView, VolumeId};
    use zeex_ui::TabViewKind;

    fn sample_image(size: usize, fill: u8) -> TabPreviewImage {
        TabPreviewImage {
            width: 4,
            height: 4,
            bgra: vec![fill; size],
        }
    }

    fn tab_tile(id: &str, stamp: &str) -> TabTile {
        TabTile {
            id: TabId::new(id).unwrap_or_else(|_| unreachable!()),
            active: false,
            volume_id: VolumeId::primary(),
            volume_label: "Internal storage".into(),
            title: "Materials".into(),
            subtitle: "Work".into(),
            folder_name: "Materials".into(),
            parent_context: "Work".into(),
            file_name: None,
            file_type_label: None,
            preview_stamp: stamp.to_owned(),
            accessible_name: "Tab 1, Materials, Work".into(),
            close_accessible_name: "Close tab 1, Materials, Work".into(),
            view_kind: TabViewKind::Folder,
            active_view: TabActiveView::Folder,
            dirty: false,
            selected: 0,
        }
    }

    #[test]
    fn preview_cache_enforces_memory_bound_lru_and_drops_wrong_stamp_or_closed_tabs() {
        let mut cache = TabPreviewCache::with_max_bytes(1000);
        let t1 = TabId::new("tab-1").unwrap_or_else(|_| unreachable!());
        let t2 = TabId::new("tab-2").unwrap_or_else(|_| unreachable!());
        let t3 = TabId::new("tab-3").unwrap_or_else(|_| unreachable!());

        assert!(cache.insert(t1.clone(), "p|a|folder".into(), sample_image(400, 1)));
        assert!(cache.insert(t2.clone(), "p|b|folder".into(), sample_image(400, 2)));
        assert_eq!(cache.used_bytes(), 800);
        assert!(cache.get(&t1, "p|a|folder").is_some());

        assert!(cache.insert(t3.clone(), "p|c|folder".into(), sample_image(400, 3)));
        assert_eq!(cache.used_bytes(), 800);
        assert_eq!(cache.evictions(), 1);
        assert!(cache.peek(&t2, "p|b|folder").is_none());
        assert!(cache.peek(&t1, "p|a|folder").is_some());
        assert!(cache.peek(&t3, "p|c|folder").is_some());

        assert!(cache.get(&t1, "p|other|folder").is_none());
        assert_eq!(cache.used_bytes(), 400);

        cache.reconcile(&[tab_tile("tab-3", "p|c|text|notes.txt")]);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.used_bytes(), 0);

        assert!(cache.insert(t3.clone(), "p|c|folder".into(), sample_image(250, 9)));
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn downsample_portrait_produces_bounded_3_by_4_opaque_bgra() {
        let src_w = 800_u32;
        let src_h = 600_u32;
        let src = vec![90_u8; (src_w * src_h * 4) as usize];
        let folder_preview = downsample_portrait_bgra(&src, src_w, src_h, 0x001d_1e22, false)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(folder_preview.width, MAX_TAB_PREVIEW_WIDTH);
        assert_eq!(folder_preview.height, MAX_TAB_PREVIEW_HEIGHT);
        assert_eq!(
            folder_preview.byte_len(),
            usize::try_from(MAX_TAB_PREVIEW_WIDTH * MAX_TAB_PREVIEW_HEIGHT * 4).unwrap_or(0)
        );
        assert!(
            folder_preview
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&[_, _, _, a]| a == 255)
        );

        let image_preview = downsample_portrait_bgra(&src, src_w, src_h, 0x001d_1e22, true)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(image_preview.width, MAX_TAB_PREVIEW_WIDTH);
        assert_eq!(image_preview.height, MAX_TAB_PREVIEW_HEIGHT);
    }

    #[test]
    fn transition_interpolates_bounds_and_corner_radius_for_expand_and_shrink() {
        let tile = RECT {
            left: 20,
            top: 100,
            right: 200,
            bottom: 340,
        };
        let viewport = RECT {
            left: 0,
            top: 64,
            right: 1200,
            bottom: 764,
        };
        let expand = TabOverviewTransition {
            started_at: Instant::now(),
            from_rect: tile,
            to_rect: viewport,
            expanding: true,
        };
        assert_eq!(expand.interpolated_rect_at(0), tile);
        assert_eq!(expand.interpolated_rect_at(1000), viewport);
        assert!((expand.corner_radius_dip_at(0) - TAB_TRANSITION_CORNER_RADIUS_DIP).abs() < 0.01);
        assert!(expand.corner_radius_dip_at(1000).abs() < 0.01);

        let shrink = TabOverviewTransition {
            started_at: Instant::now(),
            from_rect: viewport,
            to_rect: tile,
            expanding: false,
        };
        assert_eq!(shrink.interpolated_rect_at(0), viewport);
        assert_eq!(shrink.interpolated_rect_at(1000), tile);
        assert!(shrink.corner_radius_dip_at(0).abs() < 0.01);
        assert!(
            (shrink.corner_radius_dip_at(1000) - TAB_TRANSITION_CORNER_RADIUS_DIP).abs() < 0.01
        );
    }
}
