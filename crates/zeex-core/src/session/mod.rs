mod actions;
mod manager;
mod mutations;
mod navigation;
mod state;
mod types;
mod validation;
mod views;

pub const MAX_CLOSED_TABS: usize = 32;
pub const MAX_QUEUED_EVENTS: usize = 256;

pub use manager::{EventRead, SessionManager};
pub(crate) use state::PersistedSessionManagerState;
pub use types::{
    BackActionOutcome, BreadcrumbSegment, ClientKind, ClipboardMode, ClosedTabRecord,
    FolderContextAction, FsChangeEvent, FsChangeKind, NavigateUpOutcome, SelectionContextAction,
    SelectionState, SessionClipboard, SessionContextActions, SessionEvent, SessionSnapshot,
    TabActiveView, TabSnapshot,
};
pub(crate) use validation::ValidatedSessionManagerState;
