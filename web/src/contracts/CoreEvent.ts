import type { ConflictResolution } from "./ConflictResolution";
import type { ContractVersion } from "./ContractVersion";
import type { PcAccessTransportSettings } from "./PcAccessTransportSettings";
import type { SessionId } from "./SessionId";
import type { StorageEntryKind } from "./StorageEntryKind";
import type { TabId } from "./TabId";
import type { ZeexError } from "./ZeexError";

export type CoreEvent = { "type": "contract_version_reported", version: ContractVersion, } | { "type": "tab_opened", sessionId: SessionId, tabId: TabId, path: string, } | { "type": "tab_closed", sessionId: SessionId, tabId: TabId, } | { "type": "directory_listed", sessionId: SessionId, tabId: TabId, path: string, entryKinds: Array<StorageEntryKind>, } | { "type": "conflict_resolved", sessionId: SessionId, resolution: ConflictResolution, } | { "type": "pc_access_transport_updated", sessionId: SessionId, settings: PcAccessTransportSettings, } | { "type": "command_failed", sessionId: SessionId | null, error: ZeexError, };
