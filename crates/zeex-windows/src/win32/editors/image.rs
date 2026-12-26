use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT},
    UI::{
        Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
        WindowsAndMessaging::{
            CS_DBLCLKS, DefWindowProcW, RegisterClassW, WM_ERASEBKGND, WM_KILLFOCUS,
            WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
            WM_SETFOCUS, WNDCLASSW, WS_TABSTOP,
        },
    },
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};
use zeex_core::{ImageAnimationFrame, RotationDirection};
use zeex_ui::{Palette, entry_name};

use super::super::theme;
use super::super::{APP, App, Input, bounds, control, invalidate, text};
use super::tab_state::SavedImageViewport;
use super::{editor_button, editor_header_label, editor_label, focus_control};
use crate::connection::ImageViewUpdate;

pub(in crate::win32) const IMAGE_BACK: usize = 320;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const IMAGE_TITLE: usize = 321;
pub(in crate::win32) const IMAGE_ROTATE_LEFT: usize = 322;
pub(in crate::win32) const IMAGE_ROTATE_RIGHT: usize = 323;
pub(in crate::win32) const IMAGE_ZOOM_OUT: usize = 324;
pub(in crate::win32) const IMAGE_ZOOM_RESET: usize = 325;
pub(in crate::win32) const IMAGE_ZOOM_IN: usize = 326;
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::win32) const IMAGE_VIEW: usize = 327;
const IMAGE_STATUS: usize = 328;
const IMAGE_ERROR_LABEL: usize = 329;
const IMAGE_ERROR_BACK: usize = 330;

const IMAGE_VIEW_CLASS: &str = "ZeExImageView";
const ZOOM_STEP_PCT: u32 = 50;
const MIN_ZOOM_PCT: u32 = 100;
const MAX_ZOOM_PCT: u32 = 400;

pub(in crate::win32) fn register_image_class(instance: HINSTANCE) -> Result<()> {
    let name = HSTRING::from(IMAGE_VIEW_CLASS);
    let class = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(image_procedure),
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

fn signed_low(value: isize) -> i32 {
    let bits = u16::try_from(value & 0xffff).unwrap_or_default();
    i32::from(i16::from_ne_bytes(bits.to_ne_bytes()))
}

fn signed_high(value: isize) -> i32 {
    let bits = u16::try_from((value >> 16) & 0xffff).unwrap_or_default();
    i32::from(i16::from_ne_bytes(bits.to_ne_bytes()))
}

extern "system" fn image_procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if msg == WM_PAINT {
        let painted = APP.with(|state| {
            let state = state.try_borrow().ok()?;
            let app = state.as_ref()?;
            app.editors.image.paint(hwnd, app.dpi, app.palette);
            Some(())
        });
        if painted.is_none() {
            theme::paint_surface_fallback(hwnd);
        }
        return LRESULT(0);
    }
    let handled = APP.with(|state| {
        let mut state = state.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        match msg {
            WM_SETFOCUS => app.editors.image.set_focused(true, hwnd),
            WM_KILLFOCUS => app.editors.image.set_focused(false, hwnd),
            WM_LBUTTONDBLCLK => app.editors.image.reset_zoom(),
            WM_LBUTTONDOWN => {
                focus_control(hwnd);
                unsafe {
                    let _ = SetCapture(hwnd);
                }
                app.editors
                    .image
                    .begin_drag(signed_low(l.0), signed_high(l.0));
            }
            WM_MOUSEMOVE => {
                app.editors
                    .image
                    .drag_to(signed_low(l.0), signed_high(l.0), app.dpi, hwnd);
            }
            WM_LBUTTONUP => {
                if app.editors.image.end_drag() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }
            WM_MOUSEWHEEL => {
                let delta = signed_high(w.0.cast_signed());
                if delta > 0 {
                    app.editors.image.zoom(true);
                } else if delta < 0 {
                    app.editors.image.zoom(false);
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
}

enum ImageMode {
    Loading,
    Loaded {
        path: String,
        meta_subtitle: String,
        readonly: bool,
        can_rotate: bool,
        width: u32,
        height: u32,
        frames: Vec<ImageAnimationFrame>,
        frame_index: usize,
        loop_count: Option<u32>,
        completed_loops: u32,
        next_frame_at: Option<Instant>,
    },
    Error,
}

pub(super) struct ImageViewerState {
    mode: Option<ImageMode>,
    zoom: u32,
    pan: (f32, f32),
    drag_last: Option<(i32, i32)>,
    focused: bool,
    back: HWND,
    title: HWND,
    rotate_left: HWND,
    rotate_right: HWND,
    zoom_out: HWND,
    zoom_reset: HWND,
    zoom_in: HWND,
    view: HWND,
    status: HWND,
    error_label: HWND,
    error_back: HWND,
}

impl ImageViewerState {
    pub(super) fn new(root: HWND) -> Result<Self> {
        let image_class = HSTRING::from(IMAGE_VIEW_CLASS);
        let view = control(
            root,
            PCWSTR(image_class.as_ptr()),
            w!("Image preview"),
            IMAGE_VIEW,
            WS_TABSTOP,
        )?;
        Ok(Self {
            mode: None,
            zoom: MIN_ZOOM_PCT,
            pan: (0.0, 0.0),
            drag_last: None,
            focused: false,
            back: editor_button(root, IMAGE_BACK, w!("Back to files"))?,
            title: editor_header_label(root, IMAGE_TITLE, w!(""))?,
            rotate_left: editor_button(root, IMAGE_ROTATE_LEFT, w!("Rotate left 90°"))?,
            rotate_right: editor_button(root, IMAGE_ROTATE_RIGHT, w!("Rotate right 90°"))?,
            zoom_out: editor_button(root, IMAGE_ZOOM_OUT, w!("Zoom out"))?,
            zoom_reset: editor_button(root, IMAGE_ZOOM_RESET, w!("Reset zoom"))?,
            zoom_in: editor_button(root, IMAGE_ZOOM_IN, w!("Zoom in"))?,
            view,
            status: editor_label(root, IMAGE_STATUS, w!(""))?,
            error_label: editor_label(root, IMAGE_ERROR_LABEL, w!(""))?,
            error_back: editor_button(root, IMAGE_ERROR_BACK, w!("Back to files"))?,
        })
    }

    pub(super) const fn is_active(&self) -> bool {
        self.mode.is_some()
    }

    pub(super) const fn view_handle(&self) -> HWND {
        self.view
    }

    pub(super) fn matches_path(&self, target_path: &str) -> bool {
        matches!(&self.mode, Some(ImageMode::Loaded { path, .. }) if path == target_path)
    }

    pub(super) fn capture_viewport(&self) -> Option<SavedImageViewport> {
        let Some(ImageMode::Loaded { path, .. }) = &self.mode else {
            return None;
        };
        Some(SavedImageViewport {
            path: path.clone(),
            zoom: self.zoom,
            pan: self.pan,
        })
    }

    pub(super) fn restore_viewport(&mut self, viewport: &SavedImageViewport) {
        self.zoom = viewport.zoom.clamp(MIN_ZOOM_PCT, MAX_ZOOM_PCT);
        self.pan = if self.zoom == MIN_ZOOM_PCT {
            (0.0, 0.0)
        } else {
            viewport.pan
        };
        self.update_header();
    }

    pub(super) fn reset(&mut self) {
        self.mode = None;
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        self.drag_last = None;
    }

    pub(super) fn begin_loading(&mut self, path: &str) {
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        let name = entry_name(path);
        text(self.title, name);
        text(self.status, "Loading image preview…");
        self.mode = Some(ImageMode::Loading);
    }

    fn apply_loaded(&mut self, update: ImageViewUpdate, reduced_motion: bool) -> HWND {
        let notice = update.notice;
        let readonly = update.meta.readonly;
        let can_rotate = update.meta.can_rotate;
        let read_only_banner = update.meta.read_only_banner;
        let is_multi_frame = update.frames.len() > 1;
        let next_frame_at = if is_multi_frame && !reduced_motion {
            let first_delay = update
                .frames
                .first()
                .map_or(100_u32, |frame| frame.delay_ms.max(20));
            Some(Instant::now() + Duration::from_millis(u64::from(first_delay)))
        } else {
            None
        };
        let status_text = if let Some(msg) = notice {
            msg
        } else if readonly {
            read_only_banner.unwrap_or_else(|| String::from("Read-only — view and zoom only"))
        } else if update.static_fallback && reduced_motion {
            String::from("Reduced motion — showing first frame")
        } else if update.static_fallback {
            String::from("Animated image — showing static preview within memory limit")
        } else if update.truncated && is_multi_frame {
            format!(
                "Playing first {} of {} frames · Use zoom controls to inspect",
                update.frames.len(),
                update.total_frame_count
            )
        } else if !can_rotate {
            String::from("Ready · View and zoom only (lossless rotation is for PNG and JPEG)")
        } else {
            String::from("Ready · Use arrows or buttons to rotate and zoom")
        };
        self.mode = Some(ImageMode::Loaded {
            path: update.path,
            meta_subtitle: update.meta.subtitle,
            readonly,
            can_rotate,
            width: update.width,
            height: update.height,
            frames: update.frames,
            frame_index: 0,
            loop_count: update.loop_count,
            completed_loops: 0,
            next_frame_at,
        });
        self.update_header();
        text(self.status, &status_text);
        self.view
    }

    pub(super) fn tick_animation(&mut self, now: Instant, reduced_motion: bool) -> bool {
        let Some(ImageMode::Loaded {
            frames,
            frame_index,
            loop_count,
            completed_loops,
            next_frame_at,
            ..
        }) = &mut self.mode
        else {
            return false;
        };
        if frames.len() <= 1 {
            return false;
        }
        if reduced_motion {
            *next_frame_at = None;
            return false;
        }
        let Some(due) = *next_frame_at else {
            let delay = frames
                .get(*frame_index)
                .map_or(100_u32, |frame| frame.delay_ms.max(20));
            *next_frame_at = Some(now + Duration::from_millis(u64::from(delay)));
            return false;
        };
        if now < due {
            return false;
        }
        let next_index = frame_index.saturating_add(1);
        if next_index >= frames.len() {
            *completed_loops = completed_loops.saturating_add(1);
            if loop_count.is_some_and(|limit| *completed_loops >= limit) {
                *next_frame_at = None;
                return false;
            }
            *frame_index = 0;
        } else {
            *frame_index = next_index;
        }
        let delay = frames
            .get(*frame_index)
            .map_or(100_u32, |frame| frame.delay_ms.max(20));
        *next_frame_at = Some(now + Duration::from_millis(u64::from(delay)));
        true
    }

    fn apply_error(&mut self, file_name: &str, message: &str) -> HWND {
        text(self.title, &format!("Cannot open \"{file_name}\""));
        text(self.error_label, message);
        self.mode = Some(ImageMode::Error);
        self.error_back
    }

    fn update_header(&self) {
        if let Some(ImageMode::Loaded {
            path,
            meta_subtitle,
            ..
        }) = &self.mode
        {
            let name = entry_name(path);
            text(
                self.title,
                &format!("{name}  ·  {meta_subtitle}  ·  {}%", self.zoom),
            );
            text(
                self.view,
                &format!("Image preview of {name}, zoom {}%", self.zoom),
            );
        }
    }

    fn apply_zoom_step(&mut self, zoom_in: bool) {
        let next = if zoom_in {
            self.zoom.saturating_add(ZOOM_STEP_PCT).min(MAX_ZOOM_PCT)
        } else {
            self.zoom.saturating_sub(ZOOM_STEP_PCT).max(MIN_ZOOM_PCT)
        };
        self.zoom = next;
        if next == MIN_ZOOM_PCT {
            self.pan = (0.0, 0.0);
        }
    }

    fn zoom(&mut self, zoom_in: bool) {
        self.apply_zoom_step(zoom_in);
        self.update_header();
        invalidate(self.view);
    }

    fn reset_zoom(&mut self) {
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        self.update_header();
        invalidate(self.view);
    }

    fn set_focused(&mut self, focused: bool, hwnd: HWND) {
        self.focused = focused;
        invalidate(hwnd);
    }

    fn begin_drag(&mut self, x: i32, y: i32) {
        self.drag_last = Some((x, y));
    }

    fn drag_to(&mut self, x: i32, y: i32, dpi: u16, hwnd: HWND) {
        if let Some((lx, ly)) = self.drag_last {
            self.drag_last = Some((x, y));
            let dpi_f = f32::from(dpi.max(1));
            let dx = f32::from(i16::try_from(x - lx).unwrap_or(0)) * 96.0 / dpi_f;
            let dy = f32::from(i16::try_from(y - ly).unwrap_or(0)) * 96.0 / dpi_f;
            self.pan.0 += dx;
            self.pan.1 += dy;
            invalidate(hwnd);
        }
    }

    fn end_drag(&mut self) -> bool {
        self.drag_last.take().is_some()
    }

    fn paint(&self, hwnd: HWND, dpi: u16, palette: Palette) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        if let Some(ImageMode::Loaded {
            width,
            height,
            frames,
            frame_index,
            ..
        }) = &self.mode
            && let Some(frame) = frames.get(*frame_index).or_else(|| frames.first())
        {
            let zoom = self.zoom;
            let pan = self.pan;
            let focused = self.focused;
            theme::with_renderer(|drawing| {
                drawing.render_image(
                    hdc,
                    &rect,
                    dpi,
                    palette,
                    *width,
                    *height,
                    &frame.rgba_bytes,
                    zoom,
                    pan,
                    focused,
                )
            });
        }
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    fn place_header(
        &self,
        area: [i32; 3],
        left_inset: i32,
        visible: bool,
        show_controls: bool,
        show_rotate: bool,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h] = area;
        let icon_btn = (h + 4).max(36);
        let gap = pad / 2;
        let actions_w = if show_rotate {
            icon_btn * 5 + gap * 4 + pad
        } else if show_controls {
            icon_btn * 3 + gap * 2 + pad
        } else {
            0
        };
        let start_x = pad + left_inset;
        place(self.back, start_x, pad, icon_btn, h, visible);
        place(
            self.title,
            start_x + icon_btn + pad,
            pad,
            (width - left_inset - icon_btn - pad - actions_w).max(60),
            h,
            visible,
        );
        let right_edge = pad + width;
        place(
            self.zoom_in,
            right_edge - icon_btn,
            pad,
            icon_btn,
            h,
            show_controls,
        );
        place(
            self.zoom_reset,
            right_edge - icon_btn * 2 - gap,
            pad,
            icon_btn,
            h,
            show_controls,
        );
        place(
            self.zoom_out,
            right_edge - icon_btn * 3 - gap * 2,
            pad,
            icon_btn,
            h,
            show_controls,
        );
        place(
            self.rotate_right,
            right_edge - icon_btn * 4 - gap * 3,
            pad,
            icon_btn,
            h,
            show_rotate,
        );
        place(
            self.rotate_left,
            right_edge - icon_btn * 5 - gap * 4,
            pad,
            icon_btn,
            h,
            show_rotate,
        );
    }

    pub(super) fn place(
        &self,
        rect: RECT,
        area: [i32; 4],
        obscured: bool,
        left_inset: i32,
        place: &impl Fn(HWND, i32, i32, i32, i32, bool),
    ) {
        let [pad, width, h, button] = area;
        let visible = self.mode.is_some() && !obscured;
        let is_loaded = matches!(self.mode, Some(ImageMode::Loaded { .. }));
        let can_rotate = matches!(
            self.mode,
            Some(ImageMode::Loaded {
                can_rotate: true,
                ..
            })
        );
        let is_error = matches!(self.mode, Some(ImageMode::Error));
        let show_controls = visible && is_loaded;
        self.place_header(
            [pad, width, h],
            left_inset,
            visible,
            show_controls,
            show_controls && can_rotate,
            place,
        );

        let stage_top = pad + h + pad;
        let status_y = rect.bottom - pad - h;
        let stage_h = (status_y - stage_top - pad / 2).max(60);
        place(self.view, pad, stage_top, width, stage_h, show_controls);
        place(self.status, pad, status_y, width, h, visible && !is_error);

        let err_form = width.min(560);
        let err_left = pad + (width - err_form) / 2;
        place(
            self.error_label,
            err_left,
            stage_top + pad * 2,
            err_form,
            h * 3,
            visible && is_error,
        );
        place(
            self.error_back,
            err_left,
            stage_top + pad * 3 + h * 3,
            button,
            h,
            visible && is_error,
        );
    }
}

impl App {
    pub(super) fn image_preview_dimensions(&self) -> (u32, u32) {
        let rect = bounds(self.root);
        let w = u32::try_from((rect.right - rect.left).max(640)).unwrap_or(1024);
        let h = u32::try_from((rect.bottom - rect.top).max(480)).unwrap_or(768);
        (w, h)
    }

    pub(in crate::win32) fn handle_image_loaded(&mut self, update: ImageViewUpdate) {
        let path = update.path.clone();
        let view = self.editors.image.apply_loaded(update, self.reduced_motion);
        if let Some(vp) = self.editors.tab_state.pending_image_restore.take()
            && vp.path == path
        {
            self.editors.image.restore_viewport(&vp);
        }
        self.layout();
        invalidate(view);
        if !self.tabs.open && !self.editors.settings_open() {
            focus_control(view);
        }
    }

    pub(in crate::win32) fn tick_image_animation(&mut self) {
        if self
            .editors
            .image
            .tick_animation(Instant::now(), self.reduced_motion)
        {
            invalidate(self.editors.image.view);
        }
    }

    pub(in crate::win32) fn handle_image_error(&mut self, file_name: &str, message: &str) {
        let back = self.editors.image.apply_error(file_name, message);
        self.layout();
        focus_control(back);
    }

    pub(in crate::win32) fn zoom_image(&mut self, zoom_in: bool) {
        self.editors.image.zoom(zoom_in);
    }

    pub(in crate::win32) fn reset_image_zoom(&mut self) {
        self.editors.image.reset_zoom();
    }

    pub(in crate::win32) fn rotate_active_image(&mut self, direction: RotationDirection) {
        let (path, readonly, can_rotate) = match &self.editors.image.mode {
            Some(ImageMode::Loaded {
                path,
                readonly,
                can_rotate,
                ..
            }) => (path.clone(), *readonly, *can_rotate),
            _ => return,
        };
        if readonly {
            text(
                self.editors.image.status,
                "Cannot rotate — this image is read-only.",
            );
            return;
        }
        if !can_rotate {
            text(
                self.editors.image.status,
                "Lossless rotation is only supported for PNG and JPEG images.",
            );
            return;
        }
        text(self.editors.image.status, "Rotating and saving…");
        let (max_w, max_h) = self.image_preview_dimensions();
        self.send_input(Input::RotateImage {
            path,
            direction,
            max_width: max_w,
            max_height: max_h,
        });
    }

    pub(super) fn image_viewer_click(&mut self, id: usize) -> bool {
        match id {
            IMAGE_BACK | IMAGE_ERROR_BACK => self.close_image_viewer(),
            IMAGE_ROTATE_LEFT => self.rotate_active_image(RotationDirection::Left90),
            IMAGE_ROTATE_RIGHT => self.rotate_active_image(RotationDirection::Right90),
            IMAGE_ZOOM_OUT => self.zoom_image(false),
            IMAGE_ZOOM_IN => self.zoom_image(true),
            IMAGE_ZOOM_RESET => self.reset_image_zoom(),
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    fn fake_hwnd(id: usize) -> HWND {
        HWND(std::ptr::without_provenance_mut(id))
    }

    fn fake_image_state(readonly: bool, can_rotate: bool) -> ImageViewerState {
        ImageViewerState {
            mode: Some(ImageMode::Loaded {
                path: "photo.png".to_owned(),
                meta_subtitle: "6 × 4".to_owned(),
                readonly,
                can_rotate,
                width: 6,
                height: 4,
                frames: vec![ImageAnimationFrame {
                    rgba_bytes: Vec::new(),
                    delay_ms: 100,
                }],
                frame_index: 0,
                loop_count: None,
                completed_loops: 0,
                next_frame_at: None,
            }),
            zoom: MIN_ZOOM_PCT,
            pan: (12.0, -8.0),
            drag_last: None,
            focused: false,
            back: fake_hwnd(1),
            title: fake_hwnd(2),
            rotate_left: fake_hwnd(3),
            rotate_right: fake_hwnd(4),
            zoom_out: fake_hwnd(5),
            zoom_reset: fake_hwnd(6),
            zoom_in: fake_hwnd(7),
            view: fake_hwnd(8),
            status: fake_hwnd(9),
            error_label: fake_hwnd(10),
            error_back: fake_hwnd(11),
        }
    }

    fn collect_visibility(state: &ImageViewerState, settings_open: bool) -> BTreeMap<isize, bool> {
        let rect = RECT {
            left: 0,
            top: 0,
            right: 824,
            bottom: 611,
        };
        let out = RefCell::new(BTreeMap::new());
        state.place(
            rect,
            [20, 784, 36, 124],
            settings_open,
            0,
            &|hwnd, _, _, _, _, vis| {
                out.borrow_mut().insert(hwnd.0 as isize, vis);
            },
        );
        out.into_inner()
    }

    #[test]
    fn readonly_or_non_rotatable_image_hides_rotation_actions_while_preserving_zoom_and_status() {
        let readonly_state = fake_image_state(true, false);
        let vis = collect_visibility(&readonly_state, false);
        assert_eq!(
            vis.get(&(readonly_state.rotate_left.0 as isize)),
            Some(&false)
        );
        assert_eq!(
            vis.get(&(readonly_state.rotate_right.0 as isize)),
            Some(&false)
        );
        assert_eq!(vis.get(&(readonly_state.zoom_out.0 as isize)), Some(&true));
        assert_eq!(
            vis.get(&(readonly_state.zoom_reset.0 as isize)),
            Some(&true)
        );
        assert_eq!(vis.get(&(readonly_state.zoom_in.0 as isize)), Some(&true));
        assert_eq!(vis.get(&(readonly_state.view.0 as isize)), Some(&true));
        assert_eq!(vis.get(&(readonly_state.status.0 as isize)), Some(&true));

        let webp_state = fake_image_state(false, false);
        let webp_vis = collect_visibility(&webp_state, false);
        assert_eq!(
            webp_vis.get(&(webp_state.rotate_left.0 as isize)),
            Some(&false)
        );
        assert_eq!(
            webp_vis.get(&(webp_state.rotate_right.0 as isize)),
            Some(&false)
        );

        let editable_state = fake_image_state(false, true);
        let edit_vis = collect_visibility(&editable_state, false);
        assert_eq!(
            edit_vis.get(&(editable_state.rotate_left.0 as isize)),
            Some(&true)
        );
        assert_eq!(
            edit_vis.get(&(editable_state.rotate_right.0 as isize)),
            Some(&true)
        );
    }

    #[test]
    fn image_zoom_clamps_bounds_and_resets_pan_at_minimum_zoom() {
        let mut state = fake_image_state(false, true);
        state.apply_zoom_step(true);
        assert_eq!(state.zoom, 150);
        assert_eq!(state.pan, (12.0, -8.0));

        for _ in 0..10 {
            state.apply_zoom_step(true);
        }
        assert_eq!(state.zoom, MAX_ZOOM_PCT);

        for _ in 0..10 {
            state.apply_zoom_step(false);
        }
        assert_eq!(state.zoom, MIN_ZOOM_PCT);
        assert_eq!(state.pan, (0.0, 0.0));
    }

    #[test]
    fn image_animation_ticks_frames_respecting_loop_count_and_reduced_motion() {
        let mut state = fake_image_state(false, false);
        let start = Instant::now();
        state.mode = Some(ImageMode::Loaded {
            path: "anim.gif".to_owned(),
            meta_subtitle: "GIF · Animated (2 frames)".to_owned(),
            readonly: false,
            can_rotate: false,
            width: 4,
            height: 4,
            frames: vec![
                ImageAnimationFrame {
                    rgba_bytes: vec![255; 64],
                    delay_ms: 50,
                },
                ImageAnimationFrame {
                    rgba_bytes: vec![0; 64],
                    delay_ms: 50,
                },
            ],
            frame_index: 0,
            loop_count: Some(1),
            completed_loops: 0,
            next_frame_at: Some(start + Duration::from_millis(50)),
        });

        assert!(!state.tick_animation(start + Duration::from_millis(20), false));
        assert!(state.tick_animation(start + Duration::from_millis(60), false));
        assert!(matches!(
            state.mode,
            Some(ImageMode::Loaded { frame_index: 1, .. })
        ));
        assert!(!state.tick_animation(start + Duration::from_millis(120), false));
        assert!(matches!(
            state.mode,
            Some(ImageMode::Loaded {
                next_frame_at: None,
                ..
            })
        ));
        assert!(!state.tick_animation(start + Duration::from_millis(200), true));
    }
}
