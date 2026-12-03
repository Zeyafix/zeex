import type { StorageEntryKind } from "./StorageEntryKind";
import type { TrashItemId } from "./TrashItemId";
import type { TrashReason } from "./TrashReason";

export type TrashItemMetadata = { id: TrashItemId, originalRelativePath: string, originalName: string, kind: StorageEntryKind, sizeBytes: number, deletedUnixSecs: number, reason: TrashReason, };
