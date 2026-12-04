import type { LineEndingStyle } from "./LineEndingStyle";
import type { TextRevision } from "./TextRevision";

export type TextEditorSnapshot = { relativePath: string, content: string, lineEnding: LineEndingStyle, hasUtf8Bom: boolean, revision: TextRevision, isDirty: boolean, canUndo: boolean, canRedo: boolean, undoDepth: number, redoDepth: number, };
