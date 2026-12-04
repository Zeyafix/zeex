import type { ConflictOperation } from "./ConflictOperation";
import type { ConflictPolicy } from "./ConflictPolicy";
import type { ConflictPrompt } from "./ConflictPrompt";
import type { ContractVersion } from "./ContractVersion";
import type { PcAccessTransportSettings } from "./PcAccessTransportSettings";
import type { PcPairingCodeSnapshot } from "./PcPairingCodeSnapshot";
import type { PcSessionInfo } from "./PcSessionInfo";
import type { RestoreEntryOutcome } from "./RestoreEntryOutcome";
import type { SessionClipboard } from "./SessionClipboard";
import type { SessionId } from "./SessionId";
import type { StorageEntryMetadata } from "./StorageEntryMetadata";
import type { TabId } from "./TabId";
import type { TransferEntryOutcome } from "./TransferEntryOutcome";
import type { TransportSecurityMode } from "./TransportSecurityMode";
import type { TrashItemId } from "./TrashItemId";
import type { TrashItemMetadata } from "./TrashItemMetadata";
import type { ZeexError } from "./ZeexError";

export type CoreEvent = { "type": "contract_version_reported", version: ContractVersion, } | { "type": "tab_opened", sessionId: SessionId, tabId: TabId, path: string, } | { "type": "tab_closed", sessionId: SessionId, tabId: TabId, } | { "type": "directory_listed", sessionId: SessionId, tabId: TabId, path: string, entries: Array<StorageEntryMetadata>, } | { "type": "entry_created", sessionId: SessionId, entry: StorageEntryMetadata, } | { "type": "entry_renamed", sessionId: SessionId, fromPath: string, entry: StorageEntryMetadata, } | { "type": "clipboard_updated", sessionId: SessionId, clipboard: SessionClipboard | null, } | { "type": "transfer_completed", sessionId: SessionId, operation: ConflictOperation, entries: Array<TransferEntryOutcome>, appliedToAllPolicy: ConflictPolicy | null, } | { "type": "trash_items_moved", sessionId: SessionId, items: Array<TrashItemMetadata>, } | { "type": "trash_listed", sessionId: SessionId, items: Array<TrashItemMetadata>, } | { "type": "trash_restored", sessionId: SessionId, entries: Array<RestoreEntryOutcome>, appliedToAllPolicy: ConflictPolicy | null, } | { "type": "trash_item_deleted_permanently", sessionId: SessionId, itemId: TrashItemId, } | { "type": "trash_emptied", sessionId: SessionId, removedCount: number, } | { "type": "conflict_required", sessionId: SessionId, conflictId: string, prompt: ConflictPrompt, completedCount: number, remainingItems: number, } | { "type": "conflict_cancelled", sessionId: SessionId, conflictId: string, operation: ConflictOperation, completedCount: number, cancelledItems: number, } | { "type": "pc_access_transport_updated", sessionId: SessionId, settings: PcAccessTransportSettings, } | { "type": "command_failed", sessionId: SessionId | null, error: ZeexError, } | { "type": "pc_pairing_code_issued", sessionId: SessionId, pairingCode: PcPairingCodeSnapshot, } | { "type": "pc_qr_pairing_approved", sessionId: SessionId, challengeId: string, clientLabel: string, transportMode: TransportSecurityMode, } | { "type": "pc_qr_pairing_rejected", sessionId: SessionId, challengeId: string, } | { "type": "pc_sessions_listed", sessionId: SessionId, sessions: Array<PcSessionInfo>, } | { "type": "pc_session_revoked", sessionId: SessionId, targetSessionId: SessionId, revoked: boolean, } | { "type": "all_pc_sessions_revoked", sessionId: SessionId, revokedSessionIds: Array<SessionId>, };
