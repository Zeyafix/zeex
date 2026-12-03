import type { ConflictPolicy } from "./ConflictPolicy";
import type { ConflictPrompt } from "./ConflictPrompt";
import type { TrashItemId } from "./TrashItemId";
import type { TrashItemMetadata } from "./TrashItemMetadata";

export type RestoreOutcome = { "status": "restored", item: TrashItemMetadata, restoredRelativePath: string, appliedPolicy: ConflictPolicy | null, overwrittenTrashItemId: TrashItemId | null, } | { "status": "skipped", item: TrashItemMetadata, existingRelativePath: string, } | { "status": "conflict", prompt: ConflictPrompt, };
