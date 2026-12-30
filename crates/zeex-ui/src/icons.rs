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
    Settings,
    PcAccess,
    QrCode,
    KeyRound,
    Sun,
    Moon,
    Shield,
    ArrowUp,
    ZoomIn,
    ZoomOut,
    LogOut,
    ChevronLeft,
    ChevronRight,
    Lock,
    HardDrive,
    SdCard,
    Tabs,
    Search,
    ChevronUp,
    ChevronDown,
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
        Self::Settings,
        Self::PcAccess,
        Self::QrCode,
        Self::KeyRound,
        Self::Sun,
        Self::Moon,
        Self::Shield,
        Self::ArrowUp,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::LogOut,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::Lock,
        Self::HardDrive,
        Self::SdCard,
        Self::Tabs,
        Self::Search,
        Self::ChevronUp,
        Self::ChevronDown,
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
            Self::Settings => SETTINGS,
            Self::PcAccess => PC_ACCESS,
            Self::QrCode => QR_CODE,
            Self::KeyRound => KEY_ROUND,
            Self::Sun => SUN,
            Self::Moon => MOON,
            Self::Shield => SHIELD,
            Self::ArrowUp => ARROW_UP,
            Self::ZoomIn => ZOOM_IN,
            Self::ZoomOut => ZOOM_OUT,
            Self::LogOut => LOG_OUT,
            Self::ChevronLeft => CHEVRON_LEFT,
            Self::ChevronRight => CHEVRON_RIGHT,
            Self::Lock => LOCK,
            Self::HardDrive => HARD_DRIVE,
            Self::SdCard => SD_CARD,
            Self::Tabs => TABS,
            Self::Search => SEARCH,
            Self::ChevronUp => CHEVRON_UP,
            Self::ChevronDown => CHEVRON_DOWN,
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
    pub settings: MultiStroke,
    pub pc_access: MultiStroke,
    pub qr_code: MultiStroke,
    pub key_round: MultiStroke,
    pub sun: MultiStroke,
    pub moon: MultiStroke,
    pub shield: MultiStroke,
    pub arrow_up: MultiStroke,
    pub zoom_in: MultiStroke,
    pub zoom_out: MultiStroke,
    pub log_out: MultiStroke,
    pub chevron_left: MultiStroke,
    pub chevron_right: MultiStroke,
    pub lock: MultiStroke,
    pub hard_drive: MultiStroke,
    pub sd_card: MultiStroke,
    pub tabs: MultiStroke,
    pub search: MultiStroke,
    pub chevron_up: MultiStroke,
    pub chevron_down: MultiStroke,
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
    &[
        (5, 3),
        (7, 3),
        (9, 5),
        (9, 7),
        (7, 9),
        (5, 9),
        (3, 7),
        (3, 5),
        (5, 3),
    ],
    &[
        (5, 15),
        (7, 15),
        (9, 17),
        (9, 19),
        (7, 21),
        (5, 21),
        (3, 19),
        (3, 17),
        (5, 15),
    ],
    &[(8, 16), (21, 7)],
    &[(8, 8), (21, 17)],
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

const SETTINGS: MultiStroke = &[
    &[
        (10, 2),
        (14, 2),
        (15, 5),
        (18, 4),
        (20, 6),
        (19, 9),
        (22, 10),
        (22, 14),
        (19, 15),
        (20, 18),
        (18, 20),
        (15, 19),
        (14, 22),
        (10, 22),
        (9, 19),
        (6, 20),
        (4, 18),
        (5, 15),
        (2, 14),
        (2, 10),
        (5, 9),
        (4, 6),
        (6, 4),
        (9, 5),
        (10, 2),
    ],
    &[
        (10, 9),
        (14, 9),
        (15, 10),
        (15, 14),
        (14, 15),
        (10, 15),
        (9, 14),
        (9, 10),
        (10, 9),
    ],
];

const PC_ACCESS: MultiStroke = &[
    &[(4, 5), (20, 5), (20, 16), (4, 16), (4, 5)],
    &[(2, 19), (22, 19)],
];

const QR_CODE: MultiStroke = &[
    &[(3, 3), (9, 3), (9, 9), (3, 9), (3, 3)],
    &[(15, 3), (21, 3), (21, 9), (15, 9), (15, 3)],
    &[(3, 15), (9, 15), (9, 21), (3, 21), (3, 15)],
    &[(15, 15), (18, 15), (18, 18)],
    &[(21, 15), (21, 21), (15, 21)],
    &[(12, 6), (12, 9)],
    &[(6, 12), (9, 12)],
    &[(12, 12), (15, 12)],
];

const KEY_ROUND: MultiStroke = &[
    &[
        (5, 13),
        (9, 13),
        (11, 15),
        (11, 18),
        (9, 20),
        (5, 20),
        (3, 18),
        (3, 15),
        (5, 13),
    ],
    &[(10, 14), (20, 4)],
    &[(17, 7), (20, 10)],
    &[(19, 5), (21, 7)],
];

const SUN: MultiStroke = &[
    &[
        (10, 8),
        (14, 8),
        (16, 10),
        (16, 14),
        (14, 16),
        (10, 16),
        (8, 14),
        (8, 10),
        (10, 8),
    ],
    &[(12, 2), (12, 4)],
    &[(12, 20), (12, 22)],
    &[(2, 12), (4, 12)],
    &[(20, 12), (22, 12)],
    &[(5, 5), (7, 7)],
    &[(17, 17), (19, 19)],
    &[(19, 5), (17, 7)],
    &[(7, 17), (5, 19)],
];

const MOON: MultiStroke = &[&[
    (14, 3),
    (10, 5),
    (8, 9),
    (9, 14),
    (13, 17),
    (18, 17),
    (21, 14),
    (19, 19),
    (14, 21),
    (8, 20),
    (4, 16),
    (3, 10),
    (6, 5),
    (11, 3),
    (14, 3),
]];

const SHIELD: MultiStroke = &[&[
    (12, 2),
    (20, 5),
    (20, 12),
    (17, 18),
    (12, 22),
    (7, 18),
    (4, 12),
    (4, 5),
    (12, 2),
]];

const ARROW_UP: MultiStroke = &[&[(12, 19), (12, 5)], &[(6, 11), (12, 5), (18, 11)]];

const ZOOM_IN: MultiStroke = &[
    &[
        (8, 3),
        (14, 3),
        (18, 7),
        (18, 13),
        (14, 17),
        (8, 17),
        (4, 13),
        (4, 7),
        (8, 3),
    ],
    &[(16, 15), (21, 20)],
    &[(11, 7), (11, 13)],
    &[(8, 10), (14, 10)],
];

const ZOOM_OUT: MultiStroke = &[
    &[
        (8, 3),
        (14, 3),
        (18, 7),
        (18, 13),
        (14, 17),
        (8, 17),
        (4, 13),
        (4, 7),
        (8, 3),
    ],
    &[(16, 15), (21, 20)],
    &[(8, 10), (14, 10)],
];

const LOG_OUT: MultiStroke = &[
    &[(9, 21), (5, 21), (3, 19), (3, 5), (5, 3), (9, 3)],
    &[(10, 12), (21, 12)],
    &[(16, 7), (21, 12), (16, 17)],
];

const CHEVRON_LEFT: MultiStroke = &[&[(15, 6), (9, 12), (15, 18)]];

const CHEVRON_RIGHT: MultiStroke = &[&[(9, 6), (15, 12), (9, 18)]];

const LOCK: MultiStroke = &[
    &[
        (5, 11),
        (19, 11),
        (20, 12),
        (20, 20),
        (19, 21),
        (5, 21),
        (4, 20),
        (4, 12),
        (5, 11),
    ],
    &[(8, 11), (8, 7), (10, 4), (14, 4), (16, 7), (16, 11)],
];

const HARD_DRIVE: MultiStroke = &[
    &[
        (4, 13),
        (20, 13),
        (22, 15),
        (22, 19),
        (20, 21),
        (4, 21),
        (2, 19),
        (2, 15),
        (4, 13),
    ],
    &[(2, 15), (5, 6), (7, 4), (17, 4), (19, 6), (22, 15)],
    &[(6, 17), (7, 17)],
    &[(10, 17), (11, 17)],
];

const SD_CARD: MultiStroke = &[
    &[
        (6, 2),
        (14, 2),
        (19, 7),
        (19, 20),
        (17, 22),
        (7, 22),
        (5, 20),
        (5, 4),
        (6, 2),
    ],
    &[(9, 6), (9, 9)],
    &[(12, 6), (12, 9)],
    &[(15, 8), (15, 11)],
];

const TABS: MultiStroke = &[
    &[(7, 4), (17, 4)],
    &[
        (4, 9),
        (6, 7),
        (18, 7),
        (20, 9),
        (20, 19),
        (18, 21),
        (6, 21),
        (4, 19),
        (4, 9),
    ],
];

const SEARCH: MultiStroke = &[
    &[
        (8, 3),
        (14, 3),
        (18, 7),
        (18, 13),
        (14, 17),
        (8, 17),
        (4, 13),
        (4, 7),
        (8, 3),
    ],
    &[(16, 15), (21, 20)],
];

const CHEVRON_UP: MultiStroke = &[&[(6, 15), (12, 9), (18, 15)]];

const CHEVRON_DOWN: MultiStroke = &[&[(6, 9), (12, 15), (18, 9)]];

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
    settings: SETTINGS,
    pc_access: PC_ACCESS,
    qr_code: QR_CODE,
    key_round: KEY_ROUND,
    sun: SUN,
    moon: MOON,
    shield: SHIELD,
    arrow_up: ARROW_UP,
    zoom_in: ZOOM_IN,
    zoom_out: ZOOM_OUT,
    log_out: LOG_OUT,
    chevron_left: CHEVRON_LEFT,
    chevron_right: CHEVRON_RIGHT,
    lock: LOCK,
    hard_drive: HARD_DRIVE,
    sd_card: SD_CARD,
    tabs: TABS,
    search: SEARCH,
    chevron_up: CHEVRON_UP,
    chevron_down: CHEVRON_DOWN,
};
