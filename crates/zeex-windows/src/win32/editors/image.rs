use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Win32::{
    Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{BeginPaint, EndPaint, HDC, PAINTSTRUCT},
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
use zeex_core::{ImageAnimationFrame, ImageNavigationDirection, ImageSiblings, RotationDirection};
use zeex_ui::{
    ImageEdgeFeedbackKind, ImageEdgeZone, Palette, classify_image_edge_tap, entry_name,
    image_boundary_notice, image_position_label, next_image_accessible_name,
    previous_image_accessible_name,
};

use super::super::drawing_panels::ImageEdgeFeedbackDraw;
use super::super::theme;
use super::super::{APP, App, Input, bounds, control, invalidate, set_enabled, text};
use super::image_feedback::ImageEdgeFeedbackTrack;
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
pub(in crate::win32) const IMAGE_PREV: usize = 331;
pub(in crate::win32) const IMAGE_NEXT: usize = 332;

const IMAGE_VIEW_CLASS: &str = "ZeExImageView";
const ZOOM_STEP_PCT: u32 = 50;
const MIN_ZOOM_PCT: u32 = 100;
const MAX_ZOOM_PCT: u32 = 400;
const DRAG_CLICK_THRESHOLD_PX: i32 = 6;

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
            app.editors
                .image
                .paint(hwnd, app.dpi, app.palette, app.reduced_motion);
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
                let x = signed_low(l.0);
                let y = signed_high(l.0);
                let rect = bounds(hwnd);
                let width = rect.right - rect.left;
                let step_dir = app.editors.image.finish_press(x, width, app.dpi);
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(direction) = step_dir {
                    let kind = ImageEdgeFeedbackTrack::classify(
                        app.editors.image.siblings.as_ref(),
                        direction,
                        app.editors.image.pending_step_delta,
                    );
                    app.editors.image.edge_feedback.trigger(
                        direction,
                        kind,
                        Some(y),
                        Instant::now(),
                    );
                    invalidate(hwnd);
                    app.step_active_image(direction);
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
        cached_bgra: RefCell<Option<(usize, u32, Vec<u8>)>>,
    },
    Error,
}

pub(super) struct ImageViewerState {
    mode: Option<ImageMode>,
    siblings: Option<ImageSiblings>,
    request_id: u64,
    optimistic_path: Option<String>,
    step_anchor: Option<String>,
    pending_step_delta: i32,
    zoom: u32,
    pan: (f32, f32),
    press_origin: Option<(i32, i32)>,
    drag_moved: bool,
    drag_last: Option<(i32, i32)>,
    edge_feedback: ImageEdgeFeedbackTrack,
    focused: bool,
    back: HWND,
    title: HWND,
    prev: HWND,
    next: HWND,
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
            siblings: None,
            request_id: 0,
            optimistic_path: None,
            step_anchor: None,
            pending_step_delta: 0,
            zoom: MIN_ZOOM_PCT,
            pan: (0.0, 0.0),
            press_origin: None,
            drag_moved: false,
            drag_last: None,
            edge_feedback: ImageEdgeFeedbackTrack::default(),
            focused: false,
            back: editor_button(root, IMAGE_BACK, w!("Back to files"))?,
            title: editor_header_label(root, IMAGE_TITLE, w!(""))?,
            prev: editor_button(root, IMAGE_PREV, w!("Previous image"))?,
            next: editor_button(root, IMAGE_NEXT, w!("Next image"))?,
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
        self.optimistic_path.as_deref() == Some(target_path)
            || matches!(&self.mode, Some(ImageMode::Loaded { path, .. }) if path == target_path)
    }

    pub(super) const fn active_request_id(&self) -> u64 {
        self.request_id
    }

    pub(super) fn next_request_id(&mut self) -> u64 {
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.request_id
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
        self.request_id = self.request_id.wrapping_add(1);
        self.mode = None;
        self.siblings = None;
        self.optimistic_path = None;
        self.step_anchor = None;
        self.pending_step_delta = 0;
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        self.press_origin = None;
        self.drag_moved = false;
        self.drag_last = None;
        self.edge_feedback.clear();
    }

    pub(super) fn begin_loading(&mut self, path: &str) -> u64 {
        let req = self.next_request_id();
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        self.press_origin = None;
        self.drag_moved = false;
        self.drag_last = None;
        self.edge_feedback.clear();
        self.optimistic_path = Some(path.to_owned());
        self.step_anchor = None;
        self.pending_step_delta = 0;
        let name = entry_name(path);
        text(self.title, name);
        text(self.status, "Loading image preview…");
        self.mode = Some(ImageMode::Loading);
        req
    }

    #[cfg(test)]
    fn begin_step(&mut self, direction: ImageNavigationDirection) -> Option<(u64, String)> {
        let current = self.optimistic_path.clone().or_else(|| match &self.mode {
            Some(ImageMode::Loaded { path, .. }) => Some(path.clone()),
            _ => None,
        })?;
        let next_optimistic = self.siblings.as_ref().and_then(|s| match direction {
            ImageNavigationDirection::Previous => s.previous_path.clone(),
            ImageNavigationDirection::Next => s.next_path.clone(),
        });
        if let Some(target) = next_optimistic {
            self.optimistic_path = Some(target);
        }
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        self.press_origin = None;
        self.drag_moved = false;
        self.drag_last = None;
        let req = self.next_request_id();
        Some((req, current))
    }

    fn begin_coalesced_step(
        &mut self,
        direction: ImageNavigationDirection,
    ) -> Option<(u64, String, ImageNavigationDirection, u32)> {
        let anchor = if let Some(existing) = self.step_anchor.clone() {
            existing
        } else {
            let base = match &self.mode {
                Some(ImageMode::Loaded { path, .. }) => path.clone(),
                _ => self.optimistic_path.clone()?,
            };
            self.step_anchor = Some(base.clone());
            self.pending_step_delta = 0;
            base
        };
        let delta_step = match direction {
            ImageNavigationDirection::Next => 1,
            ImageNavigationDirection::Previous => -1,
        };
        self.pending_step_delta = self.pending_step_delta.saturating_add(delta_step);
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        self.press_origin = None;
        self.drag_moved = false;
        self.drag_last = None;
        let req = self.next_request_id();
        if self.pending_step_delta == 0 {
            self.step_anchor = None;
            self.optimistic_path = Some(anchor);
            return None;
        }
        let effective_dir = if self.pending_step_delta > 0 {
            ImageNavigationDirection::Next
        } else {
            ImageNavigationDirection::Previous
        };
        let steps = self.pending_step_delta.unsigned_abs();
        if steps == 1
            && let Some(target) = self.siblings.as_ref().and_then(|s| match effective_dir {
                ImageNavigationDirection::Previous => s.previous_path.clone(),
                ImageNavigationDirection::Next => s.next_path.clone(),
            })
        {
            self.optimistic_path = Some(target);
        }
        Some((req, anchor, effective_dir, steps))
    }

    fn apply_loaded(&mut self, update: ImageViewUpdate, reduced_motion: bool) -> HWND {
        let notice = update.notice;
        let readonly = update.meta.readonly;
        let can_rotate = update.meta.can_rotate;
        let read_only_banner = update.meta.read_only_banner;
        self.siblings = update.siblings;
        self.optimistic_path = Some(update.path.clone());
        self.step_anchor = None;
        self.pending_step_delta = 0;
        self.zoom = MIN_ZOOM_PCT;
        self.pan = (0.0, 0.0);
        self.press_origin = None;
        self.drag_moved = false;
        self.drag_last = None;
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
            cached_bgra: RefCell::new(None),
        });
        self.update_header();
        text(self.status, &status_text);
        self.view
    }

    pub(super) fn tick_animation(&mut self, now: Instant, reduced_motion: bool) -> bool {
        let dirty = self.edge_feedback.tick(now, reduced_motion);
        let Some(ImageMode::Loaded {
            frames,
            frame_index,
            loop_count,
            completed_loops,
            next_frame_at,
            ..
        }) = &mut self.mode
        else {
            return dirty;
        };
        if frames.len() <= 1 {
            return dirty;
        }
        if reduced_motion {
            *next_frame_at = None;
            return dirty;
        }
        let Some(due) = *next_frame_at else {
            let delay = frames
                .get(*frame_index)
                .map_or(100_u32, |frame| frame.delay_ms.max(20));
            *next_frame_at = Some(now + Duration::from_millis(u64::from(delay)));
            return dirty;
        };
        if now < due {
            return dirty;
        }
        let next_index = frame_index.saturating_add(1);
        if next_index >= frames.len() {
            *completed_loops = completed_loops.saturating_add(1);
            if loop_count.is_some_and(|limit| *completed_loops >= limit) {
                *next_frame_at = None;
                return dirty;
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
        self.step_anchor = None;
        self.pending_step_delta = 0;
        self.edge_feedback.clear();
        text(self.title, &format!("Cannot open \"{file_name}\""));
        text(self.error_label, message);
        self.mode = Some(ImageMode::Error);
        self.error_back
    }

    fn apply_boundary(&mut self, direction: ImageNavigationDirection, siblings: ImageSiblings) {
        self.step_anchor = None;
        self.pending_step_delta = 0;
        self.optimistic_path = Some(siblings.current_path.clone());
        self.edge_feedback.trigger(
            direction,
            ImageEdgeFeedbackKind::Boundary,
            None,
            Instant::now(),
        );
        let notice = image_boundary_notice(direction, &siblings);
        self.siblings = Some(siblings);
        self.update_header();
        text(self.status, &notice);
        invalidate(self.view);
    }

    fn update_header(&self) {
        if let Some(ImageMode::Loaded {
            path,
            meta_subtitle,
            ..
        }) = &self.mode
        {
            let name = entry_name(path);
            let pos = self
                .siblings
                .as_ref()
                .and_then(image_position_label)
                .map_or_else(String::new, |label| format!("  ·  {label}"));
            text(
                self.title,
                &format!("{name}{pos}  ·  {meta_subtitle}  ·  {}%", self.zoom),
            );
            text(
                self.view,
                &format!("Image preview of {name}, zoom {}%", self.zoom),
            );
        }
        let prev_label = previous_image_accessible_name(self.siblings.as_ref());
        let next_label = next_image_accessible_name(self.siblings.as_ref());
        text(self.prev, &prev_label);
        text(self.next, &next_label);
        let has_prev = self
            .siblings
            .as_ref()
            .is_some_and(|s| s.previous_path.is_some());
        let has_next = self
            .siblings
            .as_ref()
            .is_some_and(|s| s.next_path.is_some());
        set_enabled(self.prev, has_prev);
        set_enabled(self.next, has_next);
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
        } else {
            self.edge_feedback.clear();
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
        self.edge_feedback.clear();
        self.update_header();
        invalidate(self.view);
    }

    fn set_focused(&mut self, focused: bool, hwnd: HWND) {
        self.focused = focused;
        invalidate(hwnd);
    }

    fn begin_drag(&mut self, x: i32, y: i32) {
        self.press_origin = Some((x, y));
        self.drag_moved = false;
        self.drag_last = (self.zoom > MIN_ZOOM_PCT).then_some((x, y));
    }

    fn drag_to(&mut self, x: i32, y: i32, dpi: u16, hwnd: HWND) {
        if let Some((ox, oy)) = self.press_origin
            && ((x - ox).abs() > DRAG_CLICK_THRESHOLD_PX
                || (y - oy).abs() > DRAG_CLICK_THRESHOLD_PX)
        {
            self.drag_moved = true;
        }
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

    fn finish_press(&mut self, x: i32, width: i32, dpi: u16) -> Option<ImageNavigationDirection> {
        let had_press = self.press_origin.take().is_some();
        let moved = self.drag_moved;
        self.drag_moved = false;
        self.drag_last = None;
        if !had_press || moved || !matches!(self.mode, Some(ImageMode::Loaded { .. })) {
            return None;
        }
        let min_zone_px = 48.0 * f32::from(dpi.max(96)) / 96.0;
        let x_f = f32::from(i16::try_from(x).unwrap_or(0));
        let width_f = f32::from(i16::try_from(width).unwrap_or(0));
        match classify_image_edge_tap(x_f, width_f, 0.0, 0.0, min_zone_px, self.zoom, false) {
            ImageEdgeZone::Previous => Some(ImageNavigationDirection::Previous),
            ImageEdgeZone::Next => Some(ImageNavigationDirection::Next),
            ImageEdgeZone::Center => None,
        }
    }

    fn paint(&self, hwnd: HWND, dpi: u16, palette: Palette, reduced_motion: bool) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
        let rect = bounds(hwnd);
        self.paint_to_dc(hdc, rect, dpi, palette, reduced_motion);
        unsafe {
            let _ = EndPaint(hwnd, &raw const ps);
        }
    }

    pub(super) fn paint_to_dc(
        &self,
        hdc: HDC,
        rect: RECT,
        dpi: u16,
        palette: Palette,
        reduced_motion: bool,
    ) {
        if let Some(ImageMode::Loaded {
            width,
            height,
            frames,
            frame_index,
            cached_bgra,
            ..
        }) = &self.mode
            && let Some(frame) = frames.get(*frame_index).or_else(|| frames.first())
        {
            let expected_len = usize::try_from(*width)
                .ok()
                .and_then(|w| usize::try_from(*height).ok().and_then(|h| w.checked_mul(h)))
                .and_then(|px| px.checked_mul(4));
            let mut slot = cached_bgra.borrow_mut();
            let needs_build = !matches!(
                slot.as_ref(),
                Some((cached_idx, cached_surface, _))
                    if *cached_idx == *frame_index && *cached_surface == palette.surface
            );
            if needs_build {
                *slot = expected_len
                    .filter(|&len| len > 0 && frame.rgba_bytes.len() == len)
                    .map(|len| {
                        (
                            *frame_index,
                            palette.surface,
                            super::super::drawing_panels::composite_rgba_to_bgra(
                                &frame.rgba_bytes,
                                palette.surface,
                                len,
                            ),
                        )
                    });
            }
            let bgra_slice = slot.as_ref().map(|(_, _, bytes)| bytes.as_slice());
            let zoom = self.zoom;
            let pan = self.pan;
            let focused = self.focused;
            let dpi_f = f32::from(dpi.max(1));
            let edge_feedback = self
                .edge_feedback
                .evaluate(Instant::now(), reduced_motion)
                .map(|(feedback_frame, tap_y_px)| ImageEdgeFeedbackDraw {
                    frame: feedback_frame,
                    tap_y_dip: tap_y_px
                        .map(|py| f32::from(i16::try_from(py).unwrap_or(0)) * 96.0 / dpi_f),
                });
            theme::with_renderer(|drawing| {
                drawing.render_image_bgra(
                    hdc,
                    &rect,
                    dpi,
                    palette,
                    *width,
                    *height,
                    bgra_slice,
                    zoom,
                    pan,
                    focused,
                    edge_feedback,
                )
            });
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
        let gap = (pad / 2).max(4);
        let right_slots = if show_rotate {
            7
        } else if show_controls {
            5
        } else {
            0
        };
        let actions_w = if right_slots > 0 {
            icon_btn * right_slots + gap * (right_slots - 1) + pad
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
        let mut cursor = pad + width - icon_btn;
        for (hwnd, shown) in [
            (self.zoom_in, show_controls),
            (self.zoom_reset, show_controls),
            (self.zoom_out, show_controls),
            (self.rotate_right, show_rotate),
            (self.rotate_left, show_rotate),
            (self.next, show_controls),
            (self.prev, show_controls),
        ] {
            if shown {
                place(hwnd, cursor, pad, icon_btn, h, true);
                cursor -= icon_btn + gap;
            } else {
                place(hwnd, 0, 0, 1, 1, false);
            }
        }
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
        if update.request_id != self.editors.image.active_request_id() {
            return;
        }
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

    pub(in crate::win32) fn handle_image_boundary(
        &mut self,
        request_id: u64,
        direction: ImageNavigationDirection,
        siblings: ImageSiblings,
    ) {
        if request_id != self.editors.image.active_request_id() {
            return;
        }
        self.editors.image.apply_boundary(direction, siblings);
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

    pub(in crate::win32) fn handle_image_error(
        &mut self,
        request_id: u64,
        file_name: &str,
        message: &str,
    ) {
        if request_id != self.editors.image.active_request_id() {
            return;
        }
        let back = self.editors.image.apply_error(file_name, message);
        self.layout();
        focus_control(back);
    }

    pub(in crate::win32) fn step_active_image(&mut self, direction: ImageNavigationDirection) {
        let Some((request_id, current_path, effective_dir, steps)) =
            self.editors.image.begin_coalesced_step(direction)
        else {
            return;
        };
        if let Some(tab_id) = self.active_tab_id() {
            self.editors.tab_state.forget_image(&tab_id);
        }
        self.editors.tab_state.pending_image_restore = None;
        let (max_w, max_h) = self.image_preview_dimensions();
        self.send_input(Input::StepImage {
            request_id,
            current_path,
            direction: effective_dir,
            steps,
            max_width: max_w,
            max_height: max_h,
            reduced_motion: self.reduced_motion,
        });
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
        self.editors.image.step_anchor = None;
        self.editors.image.pending_step_delta = 0;
        let request_id = self.editors.image.next_request_id();
        text(self.editors.image.status, "Rotating and saving…");
        let (max_w, max_h) = self.image_preview_dimensions();
        self.send_input(Input::RotateImage {
            request_id,
            path,
            direction,
            max_width: max_w,
            max_height: max_h,
        });
    }

    pub(super) fn image_viewer_click(&mut self, id: usize) -> bool {
        match id {
            IMAGE_BACK | IMAGE_ERROR_BACK => self.close_image_viewer(),
            IMAGE_PREV => self.step_active_image(ImageNavigationDirection::Previous),
            IMAGE_NEXT => self.step_active_image(ImageNavigationDirection::Next),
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
#[path = "image_tests.rs"]
mod tests;
