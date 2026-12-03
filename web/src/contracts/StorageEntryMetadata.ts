import type { StorageEntryKind } from "./StorageEntryKind";

export type StorageEntryMetadata = { name: string, relativePath: string, kind: StorageEntryKind, sizeBytes: number, modifiedUnixSecs: number | null, readonly: boolean, };
