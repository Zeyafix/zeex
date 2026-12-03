import type { ConflictPolicy } from "./ConflictPolicy";
import type { CopyReport } from "./CopyReport";
import type { MoveReport } from "./MoveReport";
import type { TrashItemId } from "./TrashItemId";

export type TransferEntryOutcome = { "status": "copied", report: CopyReport, appliedPolicy: ConflictPolicy | null, overwrittenTrashItemId: TrashItemId | null, } | { "status": "moved", report: MoveReport, appliedPolicy: ConflictPolicy | null, overwrittenTrashItemId: TrashItemId | null, } | { "status": "skipped", sourceRelativePath: string, destinationRelativePath: string, };
