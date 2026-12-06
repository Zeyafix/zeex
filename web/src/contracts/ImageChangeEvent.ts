import type { ImageFormat } from "./ImageFormat";

export type ImageChangeEvent = { relativePath: string, format: ImageFormat, width: number, height: number, fileSizeBytes: number, revision: number, };
