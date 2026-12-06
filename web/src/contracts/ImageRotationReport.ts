import type { ExifOrientation } from "./ExifOrientation";
import type { ImageFormat } from "./ImageFormat";
import type { JpegRotationMode } from "./JpegRotationMode";
import type { RotationDirection } from "./RotationDirection";

export type ImageRotationReport = { relativePath: string, format: ImageFormat, direction: RotationDirection, jpegRotationMode: JpegRotationMode | null, width: number, height: number, orientation: ExifOrientation, fileSizeBytes: number, revision: number, invalidatedCacheEntries: number, };
