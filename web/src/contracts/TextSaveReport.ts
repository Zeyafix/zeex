import type { LineEndingStyle } from "./LineEndingStyle";
import type { TextRevision } from "./TextRevision";

export type TextSaveReport = { relativePath: string, bytesWritten: number, lineEnding: LineEndingStyle, hasUtf8Bom: boolean, revision: TextRevision, };
