import type { ConflictOperation } from "./ConflictOperation";
import type { StorageEntryKind } from "./StorageEntryKind";
import type { TrashItemId } from "./TrashItemId";

export type ConflictPrompt = { operation: ConflictOperation, sourceRelativePath: string, destinationRelativePath: string, sourceKind: StorageEntryKind, existingKind: StorageEntryKind, suggestedRenameRelativePath: string, trashItemId: TrashItemId | null, };
