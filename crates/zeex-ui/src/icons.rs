use serde::{Deserialize, Serialize};

pub type MultiStroke = &'static [&'static [(u8, u8)]];

#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ActionIcon {
    FilePlus,
    FolderPlus,
    Copy,
    Scissors,
    ClipboardPaste,
    ClipboardX,
    Pencil,
    Trash,
    Undo,
    SelectAll,
    Clear,
    Upload,
    Download,
    Open,
    FileText,
    Image,
    Save,
    Redo,
    RotateCcw,
    RotateCw,
    ZoomReset,
    ArrowLeft,
}

impl ActionIcon {
    pub const ALL: &'static [Self] = &[
        Self::FilePlus,
        Self::FolderPlus,
        Self::Copy,
        Self::Scissors,
        Self::ClipboardPaste,
        Self::ClipboardX,
        Self::Pencil,
        Self::Trash,
        Self::Undo,
        Self::SelectAll,
        Self::Clear,
        Self::Upload,
        Self::Download,
        Self::Open,
        Self::FileText,
        Self::Image,
        Self::Save,
        Self::Redo,
        Self::RotateCcw,
        Self::RotateCw,
        Self::ZoomReset,
        Self::ArrowLeft,
    ];

    #[must_use]
    pub const fn strokes(self) -> MultiStroke {
        match self {
            Self::FilePlus => FILE_PLUS,
            Self::FolderPlus => FOLDER_PLUS,
            Self::Copy => COPY,
            Self::Scissors => SCISSORS,
            Self::ClipboardPaste => CLIPBOARD_PASTE,
            Self::ClipboardX => CLIPBOARD_X,
            Self::Pencil => PENCIL,
            Self::Trash => TRASH,
            Self::Undo => UNDO,
            Self::SelectAll => SELECT_ALL,
            Self::Clear => CLEAR,
            Self::Upload => UPLOAD,
            Self::Download => DOWNLOAD,
            Self::Open => OPEN,
            Self::FileText => FILE_TEXT,
            Self::Image => IMAGE,
            Self::Save => SAVE,
            Self::Redo => REDO,
            Self::RotateCcw => ROTATE_CCW,
            Self::RotateCw => ROTATE_CW,
            Self::ZoomReset => ZOOM_RESET,
            Self::ArrowLeft => ARROW_LEFT,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct ActionIcons {
    pub file_plus: MultiStroke,
    pub folder_plus: MultiStroke,
    pub copy: MultiStroke,
    pub scissors: MultiStroke,
    pub clipboard_paste: MultiStroke,
    pub clipboard_x: MultiStroke,
    pub pencil: MultiStroke,
    pub trash: MultiStroke,
    pub undo: MultiStroke,
    pub select_all: MultiStroke,
    pub clear: MultiStroke,
    pub upload: MultiStroke,
    pub download: MultiStroke,
    pub open: MultiStroke,
    pub file_text: MultiStroke,
    pub image: MultiStroke,
    pub save: MultiStroke,
    pub redo: MultiStroke,
    pub rotate_ccw: MultiStroke,
    pub rotate_cw: MultiStroke,
    pub zoom_reset: MultiStroke,
    pub arrow_left: MultiStroke,
}

const FILE_PLUS: MultiStroke = &[
    &[
        (5, 4),
        (7, 2),
        (14, 2),
        (19, 7),
        (19, 20),
        (17, 22),
        (7, 22),
        (5, 20),
        (5, 4),
    ],
    &[(14, 2), (14, 7), (19, 7)],
    &[(12, 11), (12, 17)],
    &[(9, 14), (15, 14)],
];

const FOLDER_PLUS: MultiStroke = &[
    &[
        (2, 6),
        (4, 4),
        (9, 4),
        (12, 7),
        (20, 7),
        (22, 9),
        (22, 18),
        (20, 20),
        (4, 20),
        (2, 18),
        (2, 6),
    ],
    &[(12, 11), (12, 17)],
    &[(9, 14), (15, 14)],
];

const COPY: MultiStroke = &[
    &[(8, 8), (20, 8), (20, 20), (8, 20), (8, 8)],
    &[(4, 16), (4, 4), (16, 4)],
];

const SCISSORS: MultiStroke = &[
    &[(4, 6), (6, 4), (8, 6), (6, 8), (4, 6)],
    &[(4, 18), (6, 16), (8, 18), (6, 20), (4, 18)],
    &[(8, 8), (20, 20)],
    &[(8, 16), (20, 4)],
];

const CLIPBOARD_PASTE: MultiStroke = &[
    &[(9, 2), (15, 2), (15, 6), (9, 6), (9, 2)],
    &[(15, 4), (19, 4), (19, 20), (5, 20), (5, 4), (9, 4)],
    &[(12, 10), (12, 16)],
    &[(9, 13), (12, 16), (15, 13)],
];

const CLIPBOARD_X: MultiStroke = &[
    &[(9, 2), (15, 2), (15, 6), (9, 6), (9, 2)],
    &[(15, 4), (19, 4), (19, 20), (5, 20), (5, 4), (9, 4)],
    &[(9, 11), (15, 17)],
    &[(15, 11), (9, 17)],
];

const PENCIL: MultiStroke = &[
    &[(17, 3), (21, 7), (8, 20), (3, 21), (4, 16), (17, 3)],
    &[(14, 6), (18, 10)],
];

const TRASH: MultiStroke = &[
    &[(3, 6), (21, 6)],
    &[(8, 6), (9, 3), (15, 3), (16, 6)],
    &[(5, 6), (6, 20), (8, 21), (16, 21), (18, 20), (19, 6)],
    &[(10, 10), (10, 17)],
    &[(14, 10), (14, 17)],
];

const UNDO: MultiStroke = &[
    &[(3, 7), (3, 12), (8, 12)],
    &[
        (3, 12),
        (7, 7),
        (13, 6),
        (18, 8),
        (21, 13),
        (19, 18),
        (13, 20),
        (8, 18),
    ],
];

const SELECT_ALL: MultiStroke = &[
    &[
        (3, 5),
        (5, 3),
        (19, 3),
        (21, 5),
        (21, 19),
        (19, 21),
        (5, 21),
        (3, 19),
        (3, 5),
    ],
    &[(8, 12), (11, 15), (17, 9)],
];

const CLEAR: MultiStroke = &[&[(6, 6), (18, 18)], &[(18, 6), (6, 18)]];

const UPLOAD: MultiStroke = &[
    &[(4, 17), (4, 20), (20, 20), (20, 17)],
    &[(12, 15), (12, 4)],
    &[(7, 9), (12, 4), (17, 9)],
];

const DOWNLOAD: MultiStroke = &[
    &[(4, 17), (4, 20), (20, 20), (20, 17)],
    &[(12, 4), (12, 15)],
    &[(7, 10), (12, 15), (17, 10)],
];

const OPEN: MultiStroke = &[&[(5, 12), (19, 12)], &[(13, 6), (19, 12), (13, 18)]];

const FILE_TEXT: MultiStroke = &[
    &[
        (5, 4),
        (7, 2),
        (14, 2),
        (19, 7),
        (19, 20),
        (17, 22),
        (7, 22),
        (5, 20),
        (5, 4),
    ],
    &[(14, 2), (14, 7), (19, 7)],
    &[(9, 12), (15, 12)],
    &[(9, 16), (15, 16)],
    &[(9, 8), (11, 8)],
];

const IMAGE: MultiStroke = &[
    &[
        (3, 5),
        (5, 3),
        (19, 3),
        (21, 5),
        (21, 19),
        (19, 21),
        (5, 21),
        (3, 19),
        (3, 5),
    ],
    &[(8, 9), (9, 8), (10, 9), (9, 10), (8, 9)],
    &[(21, 15), (16, 10), (5, 21)],
];

const SAVE: MultiStroke = &[
    &[
        (4, 5),
        (6, 3),
        (17, 3),
        (21, 7),
        (21, 19),
        (19, 21),
        (5, 21),
        (3, 19),
        (3, 5),
        (4, 5),
    ],
    &[(7, 21), (7, 13), (17, 13), (17, 21)],
    &[(7, 3), (7, 8), (15, 8), (15, 3)],
];

const REDO: MultiStroke = &[
    &[(21, 7), (21, 12), (16, 12)],
    &[
        (21, 12),
        (17, 7),
        (11, 6),
        (6, 8),
        (3, 13),
        (5, 18),
        (11, 20),
        (16, 18),
    ],
];

const ROTATE_CCW: MultiStroke = &[
    &[(3, 7), (3, 12), (8, 12)],
    &[
        (3, 12),
        (5, 7),
        (10, 4),
        (16, 5),
        (20, 9),
        (20, 15),
        (16, 19),
        (10, 20),
        (6, 18),
    ],
];

const ROTATE_CW: MultiStroke = &[
    &[(21, 7), (21, 12), (16, 12)],
    &[
        (21, 12),
        (19, 7),
        (14, 4),
        (8, 5),
        (4, 9),
        (4, 15),
        (8, 19),
        (14, 20),
        (18, 18),
    ],
];

const ZOOM_RESET: MultiStroke = &[
    &[(4, 9), (4, 4), (9, 4)],
    &[(15, 4), (20, 4), (20, 9)],
    &[(20, 15), (20, 20), (15, 20)],
    &[(9, 20), (4, 20), (4, 15)],
];

const ARROW_LEFT: MultiStroke = &[&[(19, 12), (5, 12)], &[(11, 6), (5, 12), (11, 18)]];

pub const ACTION_ICONS: ActionIcons = ActionIcons {
    file_plus: FILE_PLUS,
    folder_plus: FOLDER_PLUS,
    copy: COPY,
    scissors: SCISSORS,
    clipboard_paste: CLIPBOARD_PASTE,
    clipboard_x: CLIPBOARD_X,
    pencil: PENCIL,
    trash: TRASH,
    undo: UNDO,
    select_all: SELECT_ALL,
    clear: CLEAR,
    upload: UPLOAD,
    download: DOWNLOAD,
    open: OPEN,
    file_text: FILE_TEXT,
    image: IMAGE,
    save: SAVE,
    redo: REDO,
    rotate_ccw: ROTATE_CCW,
    rotate_cw: ROTATE_CW,
    zoom_reset: ZOOM_RESET,
    arrow_left: ARROW_LEFT,
};
