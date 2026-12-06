import type { ExifOrientation } from "./ExifOrientation";
import type { ImageFormat } from "./ImageFormat";

export type ImageMetadata = { relativePath: string, format: ImageFormat, storedWidth: number, storedHeight: number, displayWidth: number, displayHeight: number, orientation: ExifOrientation, fileSizeBytes: number, revision: number, };
