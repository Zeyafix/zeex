import type {
  ConflictResolution,
  ContextAction,
  ContractVersion,
  CoreCommand,
  CoreEvent,
  PcAccessTransportSettings,
  SessionId,
  TabId
} from "./contracts/index";

interface WorkspaceSeedState {
  readonly contractVersion: ContractVersion;
  readonly sessionId: SessionId;
  readonly activeTabId: TabId | null;
  readonly activePath: string;
  readonly transport: PcAccessTransportSettings;
  readonly defaultConflictResolution: ConflictResolution;
  readonly lastEvent: CoreEvent;
}

const DEFAULT_CONTRACT_VERSION: ContractVersion = {
  major: 0,
  minor: 1,
  patch: 0
};

const DEFAULT_TRANSPORT: PcAccessTransportSettings = {
  securityMode: "tls",
  bindHost: "127.0.0.1",
  port: 8443,
  allowHttpOverrideAcknowledged: false,
  autoResetHttpToTlsOnDisable: true,
  autoResetHttpToTlsOnNetworkChange: true
};

const DEFAULT_ACTIONS: readonly ContextAction[] = [
  "open_in_new_tab",
  "close_tab"
];

function formatContractVersion(version: ContractVersion): string {
  return `${String(version.major)}.${String(version.minor)}.${String(version.patch)}`;
}

function buildInitialState(): WorkspaceSeedState {
  const sessionId: SessionId = "pc-browser-session";
  const initialEvent: CoreEvent = {
    type: "contract_version_reported",
    version: DEFAULT_CONTRACT_VERSION
  };
  return {
    contractVersion: DEFAULT_CONTRACT_VERSION,
    sessionId,
    activeTabId: null,
    activePath: "/storage/emulated/0",
    transport: DEFAULT_TRANSPORT,
    defaultConflictResolution: {
      policy: "rename",
      applyToAll: false
    },
    lastEvent: initialEvent
  };
}

function createCommand(state: WorkspaceSeedState, action: ContextAction): CoreCommand {
  if (action === "open_in_new_tab") {
    return {
      type: "open_tab",
      sessionId: state.sessionId,
      path: state.activePath
    };
  }
  if (action === "close_tab" && state.activeTabId !== null) {
    return {
      type: "close_tab",
      sessionId: state.sessionId,
      tabId: state.activeTabId
    };
  }
  return {
    type: "get_contract_version"
  };
}

function applyLocalSeedCommand(state: WorkspaceSeedState, command: CoreCommand): WorkspaceSeedState {
  switch (command.type) {
    case "open_tab": {
      const tabId: TabId = "tab-1";
      return {
        ...state,
        activeTabId: tabId,
        activePath: command.path,
        lastEvent: {
          type: "tab_opened",
          sessionId: command.sessionId,
          tabId,
          path: command.path
        }
      };
    }
    case "close_tab":
      return {
        ...state,
        activeTabId: null,
        lastEvent: {
          type: "tab_closed",
          sessionId: command.sessionId,
          tabId: command.tabId
        }
      };
    case "get_contract_version":
    case "list_directory":
    case "create_file":
    case "create_directory":
    case "rename_entry":
    case "set_clipboard":
    case "clear_clipboard":
    case "copy_entries":
    case "move_entries":
    case "paste_clipboard":
    case "move_to_trash":
    case "list_trash":
    case "restore_from_trash":
    case "delete_trash_item_permanently":
    case "empty_trash":
    case "resolve_conflict":
    case "cancel_conflict":
    case "inspect_image":
    case "load_image_preview":
    case "rotate_image":
    case "open_text_document":
    case "read_text_window":
    case "update_text_document":
    case "undo_text_document":
    case "redo_text_document":
    case "save_text_document":
    case "close_text_document":
    case "update_pc_access_transport":
    case "reset_pc_access_transport":
    case "issue_pc_pairing_code":
    case "approve_pc_qr_pairing":
    case "reject_pc_qr_pairing":
    case "list_pc_sessions":
    case "revoke_pc_session":
    case "revoke_all_pc_sessions":
      return {
        ...state,
        lastEvent: {
          type: "contract_version_reported",
          version: state.contractVersion
        }
      };
  }
}

function render(root: HTMLElement, state: WorkspaceSeedState, onAction: (action: ContextAction) => void): void {
  root.replaceChildren();

  const header = document.createElement("header");
  header.className = "bar";

  const title = document.createElement("h1");
  title.className = "title";
  title.textContent = "ZeEx PC access";

  const meta = document.createElement("span");
  meta.className = "meta";
  meta.textContent = `contract v${formatContractVersion(state.contractVersion)}`;

  header.append(title, meta);

  const panel = document.createElement("section");
  panel.className = "surface-panel";

  const grid = document.createElement("dl");
  grid.className = "status-grid";

  const rows: readonly (readonly [string, string])[] = [
    ["Transport", `${state.transport.securityMode} ${state.transport.bindHost}:${String(state.transport.port)}`],
    ["Active tab", state.activeTabId ?? "None"],
    ["Folder path", state.activePath],
    ["Last event", state.lastEvent.type]
  ];

  for (const [labelText, valueText] of rows) {
    const row = document.createElement("div");
    row.className = "status-row";

    const label = document.createElement("dt");
    label.className = "status-label";
    label.textContent = labelText;

    const value = document.createElement("dd");
    value.className = "status-value";
    value.textContent = valueText;

    row.append(label, value);
    grid.append(row);
  }

  const actionsBar = document.createElement("div");
  actionsBar.className = "actions";

  for (const action of DEFAULT_ACTIONS) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "action-button";
    button.textContent = action === "open_in_new_tab" ? "Open tab" : "Close tab";
    button.disabled = action === "close_tab" && state.activeTabId === null;
    button.addEventListener("click", () => {
      onAction(action);
    });
    actionsBar.append(button);
  }

  panel.append(grid, actionsBar);
  root.append(header, panel);
}

function mount(): void {
  const root = document.getElementById("app");
  if (root === null) {
    return;
  }

  let currentState = buildInitialState();

  const handleAction = (action: ContextAction): void => {
    const command = createCommand(currentState, action);
    currentState = applyLocalSeedCommand(currentState, command);
    render(root, currentState, handleAction);
  };

  render(root, currentState, handleAction);
}

mount();
