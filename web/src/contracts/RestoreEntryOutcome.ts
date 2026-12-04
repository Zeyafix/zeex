import type { ConflictPolicy } from "./ConflictPolicy";
import type { TrashItemId } from "./TrashItemId";
import type { TrashItemMetadata } from "./TrashItemMetadata";

export type RestoreEntryOutcome = { "status": "restored", item: TrashItemMetadata, restoredRelativePath: string, appliedPolicy: ConflictPolicy | null, overwrittenTrashItemId: TrashItemId | null, } | { "status": "skipped", item: TrashItemMetadata, existingRelativePath: string, };
