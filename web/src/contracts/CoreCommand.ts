import type { ConflictResolution } from "./ConflictResolution";
import type { PcAccessTransportSettings } from "./PcAccessTransportSettings";
import type { SessionId } from "./SessionId";
import type { TabId } from "./TabId";

export type CoreCommand = { "type": "get_contract_version" } | { "type": "open_tab", sessionId: SessionId, path: string, } | { "type": "close_tab", sessionId: SessionId, tabId: TabId, } | { "type": "list_directory", sessionId: SessionId, tabId: TabId, path: string, } | { "type": "resolve_conflict", sessionId: SessionId, resolution: ConflictResolution, } | { "type": "update_pc_access_transport", sessionId: SessionId, settings: PcAccessTransportSettings, } | { "type": "reset_pc_access_transport", sessionId: SessionId, };
