import type { LineEndingStyle } from "./LineEndingStyle";

export type ReadOnlyTextDocument = { relativePath: string, sizeBytes: number, maxEditableBytes: number, lineEnding: LineEndingStyle, hasUtf8Bom: boolean, readonly: boolean, modifiedUnixSecs: number | null, modifiedSubsecNanos: number | null, };
