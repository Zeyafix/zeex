import type { LineEndingStyle } from "./LineEndingStyle";

export type TextWindow = { relativePath: string, content: string, byteOffset: number, nextByteOffset: number, bytesConsumed: number, totalBytes: number, hasMore: boolean, hasUtf8Bom: boolean, lineEnding: LineEndingStyle, };
