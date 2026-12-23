use super::{
    App, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_NOTIFYITEMDRAW, CDRF_SKIPDEFAULT, Drawing,
    EnableWindow, FolderWindow, GetKeyState, HIMAGELIST, ILC_COLOR32, ImageList_Create,
    ImageList_Destroy, Input, Instant, LPARAM, LRESULT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT,
    LVIS_SELECTED, LVITEMW, LVM_ENSUREVISIBLE, LVM_GETCOUNTPERPAGE, LVM_GETNEXTITEM,
    LVM_GETTOPINDEX, LVM_INSERTCOLUMNW, LVM_SETBKCOLOR, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST, LVM_SETITEMCOUNT, LVM_SETITEMSTATE,
    LVM_SETUNICODEFORMAT, LVN_GETDISPINFOW, LVN_KEYDOWN, LVNI_FOCUSED, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVSICF_NOSCROLL, LVSIL_SMALL, NM_CLICK, NM_CUSTOMDRAW, NM_DBLCLK,
    NMCUSTOMDRAW, NMHDR, NMITEMACTIVATE, NMLVDISPINFOW, NMLVKEYDOWN, ROW_STYLE,
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SessionAction, SetFocus,
    SystemParametersInfoW, VIRTUAL_KEY, VK_A, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_SPACE,
    bounds, invalidate, send, text,
};
use zeex_ui::Row;

fn animations() -> bool {
    let mut enabled = 0_i32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
        .is_ok()
            && enabled != 0
    }
}

fn item_at(folder: &FolderWindow, index: u32) -> Option<&Row> {
    folder
        .rows
        .get(usize::try_from(index.checked_sub(folder.offset)?).ok()?)
}

fn fill_name(item: &mut LVITEMW, name: &str) {
    if !item.mask.contains(LVIF_TEXT) || item.pszText.is_null() || item.cchTextMax <= 0 {
        return;
    }
    let count = usize::try_from(item.cchTextMax).unwrap_or_default();
    let name = name.encode_utf16().take(count.saturating_sub(1)).chain([0]);
    for (index, value) in name.enumerate() {
        unsafe {
            item.pszText.0.add(index).write(value);
        }
    }
}

impl App {
    pub(super) fn init_list(&self) {
        send(self.list, LVM_SETUNICODEFORMAT, 1, 0);
        let column = LVCOLUMNW {
            mask: LVCF_WIDTH,
            cx: 1,
            ..Default::default()
        };
        send(self.list, LVM_INSERTCOLUMNW, 0, &raw const column as isize);
        send(
            self.list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            0,
            isize::try_from(LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER).unwrap_or_default(),
        );
        self.background();
    }

    pub(super) fn resize_rows(&self) {
        unsafe {
            let size = self.scale(i32::from(ROW_STYLE.target));
            let images = ImageList_Create(1, size, ILC_COLOR32, 1, 1);
            let previous = send(self.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, images.0);
            if previous != 0 {
                let _ = ImageList_Destroy(Some(HIMAGELIST(previous)));
            }
        }
        self.column();
    }

    pub(super) fn column(&self) {
        send(
            self.list,
            LVM_SETCOLUMNWIDTH,
            0,
            isize::try_from(bounds(self.list).right.max(1)).unwrap_or(1),
        );
    }

    pub(super) fn background(&self) {
        let color = super::theme::bgr(self.palette.surface);
        send(
            self.list,
            LVM_SETBKCOLOR,
            0,
            isize::try_from(color.0).unwrap_or_default(),
        );
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.root), None, true);
        }
        for control in [
            self.list,
            self.theme,
            self.disconnect,
            self.back,
            self.status,
        ] {
            invalidate(control);
        }
    }

    pub(super) fn display(&mut self, folder: FolderWindow) {
        let initial = self.folder.is_none();
        let previous = self.folder.replace(folder);
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        let changed = previous.as_ref().is_none_or(|old| old.path != folder.path);
        self.requested = false;
        let path = if folder.path.is_empty() {
            "Internal storage"
        } else {
            &folder.path
        };
        let status = if folder.total == 0 {
            format!("{path}   ·   Empty folder")
        } else if folder.selected > 0 {
            format!("{path}   ·   {} selected", folder.selected)
        } else {
            path.to_owned()
        };
        text(self.status, &status);
        text(
            self.back,
            if folder.selected > 0 {
                "Clear selection"
            } else {
                "Up"
            },
        );
        unsafe {
            let _ = EnableWindow(self.back, folder.selected > 0 || !folder.path.is_empty());
        }
        if initial {
            self.layout();
            self.background();
            unsafe {
                let _ = SetFocus(Some(self.list));
            }
        }
        let flags = if changed { 0 } else { LVSICF_NOSCROLL };
        send(
            self.list,
            LVM_SETITEMCOUNT,
            folder.total as usize,
            isize::try_from(flags).unwrap_or_default(),
        );
        if changed && folder.total > 0 {
            send(self.list, LVM_ENSUREVISIBLE, 0, 0);
        }
        self.column();
        self.transition = None;
        if let Some(old) = previous.filter(|_| !changed && animations()) {
            let paths = folder
                .rows
                .iter()
                .filter(|r| {
                    old.rows
                        .iter()
                        .any(|p| p.path == r.path && p.selected != r.selected)
                })
                .map(|r| r.path.clone())
                .collect::<Vec<_>>();
            if !paths.is_empty() {
                self.transition = Some((Instant::now(), paths));
            }
        }
        let mut state = LVITEMW {
            stateMask: LVIS_SELECTED,
            ..Default::default()
        };
        send(
            self.list,
            LVM_SETITEMSTATE,
            usize::MAX,
            &raw const state as isize,
        );
        state.state = LVIS_SELECTED;
        for (i, _) in folder.rows.iter().enumerate().filter(|(_, r)| r.selected) {
            send(
                self.list,
                LVM_SETITEMSTATE,
                folder.offset as usize + i,
                &raw const state as isize,
            );
        }
        invalidate(self.list);
    }

    pub(super) fn refresh(&mut self) {
        if let Some((start, _)) = &self.transition {
            if start.elapsed().as_millis() >= u128::from(ROW_STYLE.transition_ms) {
                self.transition = None;
            }
            invalidate(self.list);
        }
        let (Some(folder), Some(c)) = (&self.folder, &self.connection) else {
            return;
        };
        if self.requested || folder.total == 0 {
            return;
        }
        let first = u32::try_from(send(self.list, LVM_GETTOPINDEX, 0, 0)).unwrap_or_default();
        let visible = u32::try_from(send(self.list, LVM_GETCOUNTPERPAGE, 0, 0))
            .unwrap_or_default()
            .saturating_add(2)
            .min(zeex_core::MAX_DIRECTORY_ROWS);
        let last = first
            .saturating_add(
                visible + (visible / 2).min((zeex_core::MAX_DIRECTORY_ROWS - visible) / 2),
            )
            .min(folder.total)
            .saturating_sub(1);
        if item_at(folder, first).is_none() || item_at(folder, last).is_none() {
            self.requested = c.input.try_send(Input::Scroll(first, visible)).is_ok();
        }
    }

    fn paint(&mut self, draw: &NMCUSTOMDRAW) -> Option<LRESULT> {
        if draw.dwDrawStage == CDDS_PREPAINT {
            return Some(LRESULT(
                isize::try_from(CDRF_NOTIFYITEMDRAW).unwrap_or_default(),
            ));
        }
        if draw.dwDrawStage != CDDS_ITEMPREPAINT {
            return None;
        }
        let folder = self.folder.as_ref()?;
        let row = item_at(folder, u32::try_from(draw.dwItemSpec).ok()?)?;
        let mut draw = *draw;
        if send(
            self.list,
            windows::Win32::UI::Controls::LVM_GETITEMRECT,
            draw.dwItemSpec,
            &raw mut draw.rc as isize,
        ) == 0
        {
            return None;
        }
        draw.rc.right = bounds(self.list).right;
        let remaining = self
            .transition
            .as_ref()
            .filter(|(_, paths)| paths.contains(&row.path))
            .map_or(0., |(start, _)| {
                (1. - start.elapsed().as_secs_f32() * 1000. / f32::from(ROW_STYLE.transition_ms))
                    .max(0.)
            });
        let progress = if row.selected {
            1. - remaining
        } else {
            remaining
        };
        if self
            .drawing
            .row(&draw, row, self.palette, self.dpi, progress)
            .is_err()
        {
            self.drawing = Drawing::new().ok()?;
            return None;
        }
        Some(LRESULT(
            isize::try_from(CDRF_SKIPDEFAULT).unwrap_or_default(),
        ))
    }

    fn key(&self, key: u16) {
        let index = send(
            self.list,
            LVM_GETNEXTITEM,
            usize::MAX,
            isize::try_from(LVNI_FOCUSED).unwrap_or_default(),
        );
        let row = self
            .folder
            .as_ref()
            .and_then(|f| item_at(f, u32::try_from(index).ok()?));
        match VIRTUAL_KEY(key) {
            VK_BACK => self.submit(SessionAction::Back),
            VK_ESCAPE => self.submit(SessionAction::ClearSelection),
            VK_SPACE => {
                if let Some(row) = row {
                    self.submit(row.toggle());
                }
            }
            VK_RETURN => {
                if let Some(row) = row {
                    self.submit(row.activate());
                }
            }
            VK_A if unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0 => {
                self.submit(SessionAction::SelectAll);
            }
            _ => {}
        }
    }

    fn mouse(&self, hit: &NMITEMACTIVATE, double: bool) {
        let Some(folder) = self.folder.as_ref() else {
            return;
        };
        let Ok(index) = u32::try_from(hit.iItem) else {
            return;
        };
        let Some(row) = item_at(folder, index) else {
            return;
        };
        let toggle =
            hit.ptAction.x >= bounds(self.list).right - self.scale(i32::from(ROW_STYLE.target));
        if double {
            if !toggle && row.folder {
                self.submit(row.activate());
            }
        } else if toggle || unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0 {
            self.submit(row.toggle());
        } else {
            self.submit(row.select());
        }
    }

    pub(super) fn notify(&mut self, l: LPARAM) -> Option<LRESULT> {
        let ptr = l.0 as *mut NMHDR;
        unsafe {
            if (*ptr).hwndFrom != self.list {
                return None;
            }
            match (*ptr).code {
                NM_CUSTOMDRAW => return self.paint(&*ptr.cast::<NMCUSTOMDRAW>()),
                LVN_GETDISPINFOW => {
                    let item = &mut (*ptr.cast::<NMLVDISPINFOW>()).item;
                    let row = self
                        .folder
                        .as_ref()
                        .and_then(|f| item_at(f, u32::try_from(item.iItem).ok()?));
                    fill_name(item, &row.map_or_else(String::new, Row::label));
                }
                NM_CLICK | NM_DBLCLK => {
                    self.mouse(&*ptr.cast::<NMITEMACTIVATE>(), (*ptr).code == NM_DBLCLK);
                }
                LVN_KEYDOWN => self.key((*ptr.cast::<NMLVKEYDOWN>()).wVKey),
                _ => return None,
            }
        }
        Some(LRESULT(0))
    }
}
