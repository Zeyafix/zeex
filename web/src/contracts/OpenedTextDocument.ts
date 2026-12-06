import type { ReadOnlyTextDocument } from "./ReadOnlyTextDocument";
import type { TextEditorSnapshot } from "./TextEditorSnapshot";
import type { TextWindow } from "./TextWindow";

export type OpenedTextDocument = { "mode": "editable", documentId: string, snapshot: TextEditorSnapshot, } | { "mode": "read_only_too_large", document: ReadOnlyTextDocument, initialWindow: TextWindow, };
