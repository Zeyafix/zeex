import type { TextRevision } from "./TextRevision";

export type ConflictActualState = { "kind": "deleted" } | { "kind": "modified", revision: TextRevision, } | { "kind": "modified_too_large", sizeBytes: number, modifiedUnixSecs: number | null, modifiedSubsecNanos: number | null, };
