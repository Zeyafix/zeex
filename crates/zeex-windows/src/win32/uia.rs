#![allow(non_upper_case_globals, clippy::ref_as_ptr, clippy::inline_always)]

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc::Sender;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    System::{
        Com::SAFEARRAY,
        Ole::{SafeArrayCreateVector, SafeArrayPutElement},
        Variant::{VARIANT, VT_I4, VT_UNKNOWN},
    },
    UI::{
        Accessibility::{
            IInvokeProvider, IInvokeProvider_Impl, IRawElementProviderFragment,
            IRawElementProviderFragment_Impl, IRawElementProviderFragmentRoot,
            IRawElementProviderFragmentRoot_Impl, IRawElementProviderSimple,
            IRawElementProviderSimple_Impl, ISelectionItemProvider, ISelectionItemProvider_Impl,
            ISelectionProvider, ISelectionProvider_Impl, IToggleProvider, IToggleProvider_Impl,
            NavigateDirection, NavigateDirection_FirstChild, NavigateDirection_LastChild,
            NavigateDirection_NextSibling, NavigateDirection_Parent,
            NavigateDirection_PreviousSibling, ProviderOptions, ProviderOptions_ServerSideProvider,
            ProviderOptions_UseComThreading, StructureChangeType_ChildrenInvalidated, ToggleState,
            ToggleState_Off, ToggleState_On, UIA_AutomationFocusChangedEventId,
            UIA_AutomationIdPropertyId, UIA_CheckBoxControlTypeId, UIA_ControlTypePropertyId,
            UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId, UIA_IsContentElementPropertyId,
            UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId,
            UIA_IsKeyboardFocusablePropertyId, UIA_ListControlTypeId, UIA_ListItemControlTypeId,
            UIA_NamePropertyId, UIA_PROPERTY_ID, UIA_PositionInSetPropertyId,
            UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId,
            UIA_SelectionPatternId, UIA_SizeOfSetPropertyId, UIA_TogglePatternId,
            UIA_ToggleToggleStatePropertyId, UiaAppendRuntimeId, UiaClientsAreListening,
            UiaHostProviderFromHwnd, UiaRaiseAutomationEvent,
            UiaRaiseAutomationPropertyChangedEvent, UiaRaiseStructureChangedEvent, UiaRect,
        },
        WindowsAndMessaging::{GetClientRect, PostMessageW, WM_APP},
    },
};
use windows::core::{BOOL, Error, IUnknown, Interface, Result, implement};
use windows_core::IUnknownImpl;
use zeex_core::SessionAction;
use zeex_ui::{
    FOLDER_LIST_CONTAINER_ID, FOLDER_LIST_CONTAINER_NAME, FolderSemantics, NavigationAction, Rect,
    RowFocusPart, SemanticNode, runtime_id_parts, stable_node_id,
};

use crate::connection::Input;

pub(super) const WM_APP_UIA_FOCUS: u32 = WM_APP + 1;
pub(super) const WM_APP_UIA_OPEN_FILE: u32 = WM_APP + 2;

#[derive(Default)]
pub(super) struct UiaSnapshot {
    pub hwnd: isize,
    pub dpi: u16,
    pub has_window_focus: bool,
    pub first_visible: u32,
    pub semantics: Option<FolderSemantics>,
    pub pending_focus: Option<(String, RowFocusPart)>,
    pub pending_open: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct UiaBridge {
    pub state: Arc<Mutex<UiaSnapshot>>,
    pub actions: Arc<Mutex<Option<Sender<Input>>>>,
}

impl UiaBridge {
    pub(super) fn new(hwnd: HWND, dpi: u16) -> Self {
        Self {
            state: Arc::new(Mutex::new(UiaSnapshot {
                hwnd: hwnd.0 as isize,
                dpi: dpi.max(1),
                has_window_focus: false,
                first_visible: 0,
                semantics: None,
                pending_focus: None,
                pending_open: None,
            })),
            actions: Arc::new(Mutex::new(None)),
        }
    }

    pub(super) fn set_sender(&self, sender: Option<Sender<Input>>) {
        if let Ok(mut guard) = self.actions.lock() {
            *guard = sender;
        }
    }

    pub(super) fn update(
        &self,
        dpi: u16,
        has_window_focus: bool,
        first_visible: u32,
        semantics: Option<FolderSemantics>,
    ) {
        if let Ok(mut guard) = self.state.lock() {
            guard.dpi = dpi.max(1);
            guard.has_window_focus = has_window_focus;
            guard.first_visible = first_visible;
            guard.semantics = semantics;
        }
    }

    pub(super) fn take_pending_focus(&self) -> Option<(String, RowFocusPart)> {
        self.state.lock().ok()?.pending_focus.take()
    }

    pub(super) fn take_pending_open(&self) -> Option<String> {
        self.state.lock().ok()?.pending_open.take()
    }

    fn request_open_file(&self, path: &str) {
        let hwnd = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            guard.pending_open = Some(path.to_owned());
            HWND(guard.hwnd as *mut _)
        };
        if !hwnd.0.is_null() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_UIA_OPEN_FILE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn hwnd(&self) -> HWND {
        let raw = self.state.lock().map_or(0, |guard| guard.hwnd);
        HWND(raw as *mut _)
    }

    fn dpi(&self) -> u16 {
        self.state.lock().map_or(96, |guard| guard.dpi.max(1))
    }

    fn dispatch(&self, action: SessionAction) {
        let first_visible = self.state.lock().map_or(0, |guard| guard.first_visible);
        let input = match action {
            SessionAction::NavigateTo { path } => {
                Input::Navigate(NavigationAction::NavigateTo { path }, first_visible)
            }
            SessionAction::Back => Input::Navigate(NavigationAction::Back, first_visible),
            SessionAction::NavigateUp => {
                Input::Navigate(NavigationAction::NavigateUp, first_visible)
            }
            SessionAction::NavigateToBreadcrumb { index } => {
                Input::Navigate(NavigationAction::Breadcrumb { index }, first_visible)
            }
            other => Input::Action(other),
        };
        if let Ok(guard) = self.actions.lock()
            && let Some(sender) = guard.as_ref()
        {
            let _ = sender.try_send(input);
        }
    }

    fn request_focus(&self, path: &str, part: RowFocusPart) {
        let hwnd = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            guard.pending_focus = Some((path.to_owned(), part));
            HWND(guard.hwnd as *mut _)
        };
        if !hwnd.0.is_null() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_UIA_FOCUS, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn dip_to_screen_rect(&self, rect: Rect) -> UiaRect {
        let hwnd = self.hwnd();
        let dpi = i32::from(self.dpi());
        let mut top_left = POINT {
            x: rect.x.saturating_mul(dpi) / 96,
            y: rect.y.saturating_mul(dpi) / 96,
        };
        let width = i32::try_from(rect.width)
            .unwrap_or(i32::MAX)
            .saturating_mul(dpi)
            / 96;
        let height = i32::try_from(rect.height)
            .unwrap_or(i32::MAX)
            .saturating_mul(dpi)
            / 96;
        unsafe {
            let _ = ClientToScreen(hwnd, &raw mut top_left);
        }
        UiaRect {
            left: f64::from(top_left.x),
            top: f64::from(top_left.y),
            width: f64::from(width.max(0)),
            height: f64::from(height.max(0)),
        }
    }

    fn container_rect(&self) -> UiaRect {
        let hwnd = self.hwnd();
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &raw mut rect);
        }
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        unsafe {
            let _ = ClientToScreen(hwnd, &raw mut top_left);
        }
        UiaRect {
            left: f64::from(top_left.x),
            top: f64::from(top_left.y),
            width: f64::from((rect.right - rect.left).max(0)),
            height: f64::from((rect.bottom - rect.top).max(0)),
        }
    }

    fn find_node(&self, path: &str, part: RowFocusPart) -> Option<(SemanticNode, u32, bool)> {
        let guard = self.state.lock().ok()?;
        let sem = guard.semantics.as_ref()?;
        let id = stable_node_id(path, part);
        let node = sem.find_by_stable_id(&id)?.clone();
        Some((node, sem.total, guard.has_window_focus))
    }

    fn row_paths(&self) -> Vec<String> {
        let Ok(guard) = self.state.lock() else {
            return Vec::new();
        };
        let Some(sem) = guard.semantics.as_ref() else {
            return Vec::new();
        };
        sem.nodes
            .iter()
            .filter(|node| node.part == RowFocusPart::Row)
            .map(|node| node.path.clone())
            .collect()
    }

    pub(super) fn root_provider(&self) -> IRawElementProviderSimple {
        ListProvider {
            bridge: self.clone(),
        }
        .into()
    }

    pub(super) fn raise_focus(&self, path: Option<(&str, RowFocusPart)>) {
        if !unsafe { UiaClientsAreListening().as_bool() } {
            return;
        }
        let target: IRawElementProviderSimple = match path {
            Some((item, RowFocusPart::Row)) => RowProvider {
                bridge: self.clone(),
                path: item.to_owned(),
            }
            .into(),
            Some((item, RowFocusPart::Toggle)) => ToggleProvider {
                bridge: self.clone(),
                path: item.to_owned(),
            }
            .into(),
            None => self.root_provider(),
        };
        unsafe {
            let _ = UiaRaiseAutomationEvent(&target, UIA_AutomationFocusChangedEventId);
        }
    }

    pub(super) fn raise_selection_changed(&self, path: &str, old: bool, new: bool) {
        if old == new || !unsafe { UiaClientsAreListening().as_bool() } {
            return;
        }
        let row: IRawElementProviderSimple = RowProvider {
            bridge: self.clone(),
            path: path.to_owned(),
        }
        .into();
        let toggle: IRawElementProviderSimple = ToggleProvider {
            bridge: self.clone(),
            path: path.to_owned(),
        }
        .into();
        let old_toggle = if old {
            ToggleState_On.0
        } else {
            ToggleState_Off.0
        };
        let new_toggle = if new {
            ToggleState_On.0
        } else {
            ToggleState_Off.0
        };
        unsafe {
            let _ = UiaRaiseAutomationPropertyChangedEvent(
                &row,
                UIA_SelectionItemIsSelectedPropertyId,
                &VARIANT::from(old),
                &VARIANT::from(new),
            );
            let _ = UiaRaiseAutomationPropertyChangedEvent(
                &toggle,
                UIA_ToggleToggleStatePropertyId,
                &VARIANT::from(old_toggle),
                &VARIANT::from(new_toggle),
            );
        }
    }

    pub(super) fn raise_structure_changed(&self) {
        if !unsafe { UiaClientsAreListening().as_bool() } {
            return;
        }
        let root = self.root_provider();
        unsafe {
            let _ = UiaRaiseStructureChangedEvent(
                &root,
                StructureChangeType_ChildrenInvalidated,
                std::ptr::null_mut(),
                0,
            );
        }
    }
}

fn i32_safearray(values: &[i32]) -> Result<*mut SAFEARRAY> {
    unsafe {
        let array = SafeArrayCreateVector(VT_I4, 0, u32::try_from(values.len()).unwrap_or(0));
        if array.is_null() {
            return Err(Error::from_thread());
        }
        for (index, &value) in values.iter().enumerate() {
            let idx = i32::try_from(index).unwrap_or(0);
            SafeArrayPutElement(array, &raw const idx, (&raw const value).cast())?;
        }
        Ok(array)
    }
}

fn unknown_safearray(items: &[IUnknown]) -> Result<*mut SAFEARRAY> {
    unsafe {
        let array = SafeArrayCreateVector(VT_UNKNOWN, 0, u32::try_from(items.len()).unwrap_or(0));
        if array.is_null() {
            return Err(Error::from_thread());
        }
        for (index, item) in items.iter().enumerate() {
            let idx = i32::try_from(index).unwrap_or(0);
            SafeArrayPutElement(array, &raw const idx, item.as_raw())?;
        }
        Ok(array)
    }
}

#[allow(clippy::cast_possible_truncation)]
fn round_i32(value: f64) -> i32 {
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    ISelectionProvider
)]
struct ListProvider {
    bridge: UiaBridge,
}

impl IRawElementProviderSimple_Impl for ListProvider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(
        &self,
        pattern_id: windows::Win32::UI::Accessibility::UIA_PATTERN_ID,
    ) -> Result<IUnknown> {
        if pattern_id == UIA_SelectionPatternId {
            let selection: ISelectionProvider = self.to_interface();
            return Ok(selection.into());
        }
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property_id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        match property_id {
            UIA_ControlTypePropertyId => Ok(VARIANT::from(UIA_ListControlTypeId.0)),
            UIA_AutomationIdPropertyId => Ok(VARIANT::from(FOLDER_LIST_CONTAINER_ID)),
            UIA_NamePropertyId => Ok(VARIANT::from(FOLDER_LIST_CONTAINER_NAME)),
            UIA_IsControlElementPropertyId
            | UIA_IsContentElementPropertyId
            | UIA_IsEnabledPropertyId
            | UIA_IsKeyboardFocusablePropertyId => Ok(VARIANT::from(true)),
            UIA_HasKeyboardFocusPropertyId => {
                let focused = self.bridge.state.lock().is_ok_and(|guard| {
                    guard.has_window_focus
                        && guard
                            .semantics
                            .as_ref()
                            .is_none_or(|sem| sem.focused_node_id.is_none())
                });
                Ok(VARIANT::from(focused))
            }
            _ => Ok(VARIANT::default()),
        }
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(self.bridge.hwnd()) }
    }
}

impl IRawElementProviderFragment_Impl for ListProvider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        let rows = self.bridge.row_paths();
        let target = match direction {
            NavigateDirection_FirstChild => rows.first(),
            NavigateDirection_LastChild => rows.last(),
            _ => None,
        };
        if let Some(path) = target {
            Ok(RowProvider {
                bridge: self.bridge.clone(),
                path: path.clone(),
            }
            .into())
        } else {
            Err(Error::empty())
        }
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        Ok(self.bridge.container_rect())
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for ListProvider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        let hwnd = self.bridge.hwnd();
        let dpi = f64::from(self.bridge.dpi());
        let mut pt = POINT {
            x: round_i32(x),
            y: round_i32(y),
        };
        unsafe {
            let _ = ScreenToClient(hwnd, &raw mut pt);
        }
        let dip_x = round_i32(f64::from(pt.x) * 96.0 / dpi);
        let dip_y = round_i32(f64::from(pt.y) * 96.0 / dpi);
        let hit = self.bridge.state.lock().ok().and_then(|guard| {
            guard
                .semantics
                .as_ref()
                .and_then(|sem| sem.hit_test(dip_x, dip_y))
                .map(|node| (node.path.clone(), node.part))
        });
        match hit {
            Some((path, RowFocusPart::Toggle)) => Ok(ToggleProvider {
                bridge: self.bridge.clone(),
                path,
            }
            .into()),
            Some((path, RowFocusPart::Row)) => Ok(RowProvider {
                bridge: self.bridge.clone(),
                path,
            }
            .into()),
            None => Ok(self.to_interface()),
        }
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        let focused = self.bridge.state.lock().ok().and_then(|guard| {
            if !guard.has_window_focus {
                return None;
            }
            let sem = guard.semantics.as_ref()?;
            let id = sem.focused_node_id.as_deref()?;
            let node = sem.find_by_stable_id(id)?;
            Some((node.path.clone(), node.part))
        });
        match focused {
            Some((path, RowFocusPart::Row)) => Ok(RowProvider {
                bridge: self.bridge.clone(),
                path,
            }
            .into()),
            Some((path, RowFocusPart::Toggle)) => Ok(ToggleProvider {
                bridge: self.bridge.clone(),
                path,
            }
            .into()),
            None => Ok(self.to_interface()),
        }
    }
}

impl ISelectionProvider_Impl for ListProvider_Impl {
    fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
        let selected_paths: Vec<String> = self
            .bridge
            .state
            .lock()
            .ok()
            .and_then(|guard| {
                guard.semantics.as_ref().map(|sem| {
                    sem.nodes
                        .iter()
                        .filter(|node| node.part == RowFocusPart::Row && node.selected)
                        .map(|node| node.path.clone())
                        .collect()
                })
            })
            .unwrap_or_default();
        let items: Vec<IUnknown> = selected_paths
            .into_iter()
            .map(|path| {
                let provider: IRawElementProviderSimple = RowProvider {
                    bridge: self.bridge.clone(),
                    path,
                }
                .into();
                provider.into()
            })
            .collect();
        unknown_safearray(&items)
    }

    fn CanSelectMultiple(&self) -> Result<BOOL> {
        Ok(BOOL(1))
    }

    fn IsSelectionRequired(&self) -> Result<BOOL> {
        Ok(BOOL(0))
    }
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IInvokeProvider,
    ISelectionItemProvider
)]
struct RowProvider {
    bridge: UiaBridge,
    path: String,
}

impl IRawElementProviderSimple_Impl for RowProvider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(
        &self,
        pattern_id: windows::Win32::UI::Accessibility::UIA_PATTERN_ID,
    ) -> Result<IUnknown> {
        if pattern_id == UIA_InvokePatternId {
            let invoke: IInvokeProvider = self.to_interface();
            return Ok(invoke.into());
        }
        if pattern_id == UIA_SelectionItemPatternId {
            let item: ISelectionItemProvider = self.to_interface();
            return Ok(item.into());
        }
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property_id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let info = self.bridge.find_node(&self.path, RowFocusPart::Row);
        match property_id {
            UIA_ControlTypePropertyId => Ok(VARIANT::from(UIA_ListItemControlTypeId.0)),
            UIA_AutomationIdPropertyId => Ok(VARIANT::from(
                stable_node_id(&self.path, RowFocusPart::Row).as_str(),
            )),
            UIA_NamePropertyId => Ok(info
                .map(|(node, _, _)| VARIANT::from(node.name.as_str()))
                .unwrap_or_default()),
            UIA_IsControlElementPropertyId
            | UIA_IsContentElementPropertyId
            | UIA_IsEnabledPropertyId
            | UIA_IsKeyboardFocusablePropertyId => Ok(VARIANT::from(true)),
            UIA_HasKeyboardFocusPropertyId => {
                Ok(VARIANT::from(info.is_some_and(|(node, _, win_focus)| {
                    win_focus && node.focused
                })))
            }
            UIA_PositionInSetPropertyId => Ok(info
                .and_then(|(node, _, _)| i32::try_from(node.row_index.saturating_add(1)).ok())
                .map(VARIANT::from)
                .unwrap_or_default()),
            UIA_SizeOfSetPropertyId => Ok(info
                .and_then(|(_, total, _)| i32::try_from(total).ok())
                .map(VARIANT::from)
                .unwrap_or_default()),
            _ => Ok(VARIANT::default()),
        }
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IRawElementProviderFragment_Impl for RowProvider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        match direction {
            NavigateDirection_Parent => Ok(ListProvider {
                bridge: self.bridge.clone(),
            }
            .into()),
            NavigateDirection_FirstChild | NavigateDirection_LastChild => Ok(ToggleProvider {
                bridge: self.bridge.clone(),
                path: self.path.clone(),
            }
            .into()),
            NavigateDirection_NextSibling | NavigateDirection_PreviousSibling => {
                let rows = self.bridge.row_paths();
                let pos = rows.iter().position(|item| item == &self.path);
                let target = pos.and_then(|index| {
                    if direction == NavigateDirection_NextSibling {
                        rows.get(index.saturating_add(1))
                    } else {
                        index.checked_sub(1).and_then(|prev| rows.get(prev))
                    }
                });
                if let Some(next_path) = target {
                    Ok(RowProvider {
                        bridge: self.bridge.clone(),
                        path: next_path.clone(),
                    }
                    .into())
                } else {
                    Err(Error::empty())
                }
            }
            _ => Err(Error::empty()),
        }
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let [kind, hi, lo] = runtime_id_parts(&self.path, RowFocusPart::Row);
        let prefix = i32::try_from(UiaAppendRuntimeId).unwrap_or(3);
        i32_safearray(&[prefix, kind, hi, lo])
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        if let Some((node, _, _)) = self.bridge.find_node(&self.path, RowFocusPart::Row) {
            Ok(self.bridge.dip_to_screen_rect(node.bounds))
        } else {
            Ok(UiaRect::default())
        }
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        self.bridge.request_focus(&self.path, RowFocusPart::Row);
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(ListProvider {
            bridge: self.bridge.clone(),
        }
        .into())
    }
}

impl IInvokeProvider_Impl for RowProvider_Impl {
    fn Invoke(&self) -> Result<()> {
        if let Some((node, _, _)) = self.bridge.find_node(&self.path, RowFocusPart::Row) {
            if matches!(node.primary_action, SessionAction::NavigateTo { .. }) {
                self.bridge.dispatch(node.primary_action);
            } else {
                self.bridge.request_open_file(&self.path);
            }
        }
        Ok(())
    }
}

impl ISelectionItemProvider_Impl for RowProvider_Impl {
    fn Select(&self) -> Result<()> {
        if let Some((node, _, _)) = self.bridge.find_node(&self.path, RowFocusPart::Row)
            && let Some(action) = node.select_action
        {
            self.bridge.dispatch(action);
        }
        Ok(())
    }

    fn AddToSelection(&self) -> Result<()> {
        if let Some((node, _, _)) = self.bridge.find_node(&self.path, RowFocusPart::Row)
            && !node.selected
        {
            self.bridge.dispatch(node.toggle_action);
        }
        Ok(())
    }

    fn RemoveFromSelection(&self) -> Result<()> {
        if let Some((node, _, _)) = self.bridge.find_node(&self.path, RowFocusPart::Row)
            && node.selected
        {
            self.bridge.dispatch(node.toggle_action);
        }
        Ok(())
    }

    fn IsSelected(&self) -> Result<BOOL> {
        let selected = self
            .bridge
            .find_node(&self.path, RowFocusPart::Row)
            .is_some_and(|(node, _, _)| node.selected);
        Ok(BOOL::from(selected))
    }

    fn SelectionContainer(&self) -> Result<IRawElementProviderSimple> {
        Ok(self.bridge.root_provider())
    }
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IToggleProvider
)]
struct ToggleProvider {
    bridge: UiaBridge,
    path: String,
}

impl IRawElementProviderSimple_Impl for ToggleProvider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(
        &self,
        pattern_id: windows::Win32::UI::Accessibility::UIA_PATTERN_ID,
    ) -> Result<IUnknown> {
        if pattern_id == UIA_TogglePatternId {
            let toggle: IToggleProvider = self.to_interface();
            return Ok(toggle.into());
        }
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property_id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let info = self.bridge.find_node(&self.path, RowFocusPart::Toggle);
        match property_id {
            UIA_ControlTypePropertyId => Ok(VARIANT::from(UIA_CheckBoxControlTypeId.0)),
            UIA_AutomationIdPropertyId => Ok(VARIANT::from(
                stable_node_id(&self.path, RowFocusPart::Toggle).as_str(),
            )),
            UIA_NamePropertyId => Ok(info
                .map(|(node, _, _)| VARIANT::from(node.name.as_str()))
                .unwrap_or_default()),
            UIA_IsControlElementPropertyId
            | UIA_IsContentElementPropertyId
            | UIA_IsEnabledPropertyId
            | UIA_IsKeyboardFocusablePropertyId => Ok(VARIANT::from(true)),
            UIA_HasKeyboardFocusPropertyId => {
                Ok(VARIANT::from(info.is_some_and(|(node, _, win_focus)| {
                    win_focus && node.focused
                })))
            }
            _ => Ok(VARIANT::default()),
        }
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        Err(Error::empty())
    }
}

impl IRawElementProviderFragment_Impl for ToggleProvider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        match direction {
            NavigateDirection_Parent => Ok(RowProvider {
                bridge: self.bridge.clone(),
                path: self.path.clone(),
            }
            .into()),
            _ => Err(Error::empty()),
        }
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        let [kind, hi, lo] = runtime_id_parts(&self.path, RowFocusPart::Toggle);
        let prefix = i32::try_from(UiaAppendRuntimeId).unwrap_or(3);
        i32_safearray(&[prefix, kind, hi, lo])
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        if let Some((node, _, _)) = self.bridge.find_node(&self.path, RowFocusPart::Toggle) {
            Ok(self.bridge.dip_to_screen_rect(node.bounds))
        } else {
            Ok(UiaRect::default())
        }
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        self.bridge.request_focus(&self.path, RowFocusPart::Toggle);
        Ok(())
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        Ok(ListProvider {
            bridge: self.bridge.clone(),
        }
        .into())
    }
}

impl IToggleProvider_Impl for ToggleProvider_Impl {
    fn Toggle(&self) -> Result<()> {
        if let Some((node, _, _)) = self.bridge.find_node(&self.path, RowFocusPart::Toggle) {
            self.bridge.dispatch(node.toggle_action);
        }
        Ok(())
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        let selected = self
            .bridge
            .find_node(&self.path, RowFocusPart::Toggle)
            .is_some_and(|(node, _, _)| node.selected);
        Ok(if selected {
            ToggleState_On
        } else {
            ToggleState_Off
        })
    }
}
