package com.zeex.app

import android.media.Image
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import java.nio.ByteBuffer
import kotlin.math.max
import kotlin.math.roundToInt

internal data class YuvFrameSpec(
    val yBytes: ByteArray,
    val uBytes: ByteArray,
    val vBytes: ByteArray,
    val cropLeft: Int,
    val cropTop: Int,
    val cropWidth: Int,
    val cropHeight: Int,
    val yRowStride: Int,
    val yPixelStride: Int,
    val uvRowStride: Int,
    val uvPixelStride: Int,
    val fullRange: Boolean,
    val bt709: Boolean,
)

internal data class ElementaryDecodeRequest(
    val mimeType: String,
    val width: Int,
    val height: Int,
    val codecConfig: ByteArray?,
    val frameData: ByteArray,
    val boundPx: Int,
)

internal data class SplitCsd(
    val csd0: ByteArray?,
    val csd1: ByteArray?,
)

private data class YuvColorMatrix(
    val fullRange: Boolean,
    val rv: Int,
    val gu: Int,
    val gv: Int,
    val bu: Int,
)

private const val HEADER_BYTES = 8
private const val RGBA_BYTES_PER_PIXEL = 4
private const val MAX_VIDEO_DIM = 16_384
private const val MAX_FRAME_BYTES = 8 * 1024 * 1024
private const val MIN_INPUT_SIZE = 65_536
private const val INPUT_TIMEOUT_US = 20_000L
private const val OUTPUT_TIMEOUT_US = 15_000L
private const val MAX_OUTPUT_POLLS = 40
private const val MAX_DECODERS_TO_TRY = 3
private const val BYTE_MASK = 0xFF
private const val OPAQUE_ALPHA = 0xFF.toByte()
private const val HALF_OFFSET = 128
private const val LIMITED_Y_OFFSET = 16
private const val FIXED_SCALE = 1024
private const val FIXED_HALF = 512
private const val SHIFT_BITS = 10
private const val LIMITED_Y_SCALE = 1192
private const val BT601_LIMITED_RV = 1634
private const val BT601_LIMITED_GU = 400
private const val BT601_LIMITED_GV = 833
private const val BT601_LIMITED_BU = 2066
private const val BT601_FULL_RV = 1436
private const val BT601_FULL_GU = 352
private const val BT601_FULL_GV = 731
private const val BT601_FULL_BU = 1815
private const val BT709_LIMITED_RV = 1836
private const val BT709_LIMITED_GU = 218
private const val BT709_LIMITED_GV = 546
private const val BT709_LIMITED_BU = 2163
private const val BT709_FULL_RV = 1613
private const val BT709_FULL_GU = 192
private const val BT709_FULL_GV = 479
private const val BT709_FULL_BU = 1901
private const val AVC_NAL_TYPE_MASK = 0x1F
private const val AVC_NAL_SPS = 7
private const val AVC_NAL_PPS = 8
private const val START_CODE_SHORT_LEN = 3
private const val START_CODE_LONG_LEN = 4
private const val MIME_AVC = "video/avc"

internal object AndroidElementaryFrameDecoder {
    fun decodePacked(request: ElementaryDecodeRequest): ByteArray? {
        val valid =
            request.width in 1..MAX_VIDEO_DIM &&
                request.height in 1..MAX_VIDEO_DIM &&
                request.frameData.isNotEmpty() &&
                request.frameData.size <= MAX_FRAME_BYTES &&
                request.boundPx > 0
        if (!valid) return null
        val fromListed =
            findCandidateDecoders(request.mimeType).firstNotNullOfOrNull { name ->
                runCatching { runCodecSession(MediaCodec.createByCodecName(name), request) }.getOrNull()
            }
        return fromListed ?: runCatching {
            runCodecSession(MediaCodec.createDecoderByType(request.mimeType), request)
        }.getOrNull()
    }

    private fun findCandidateDecoders(mimeType: String): List<String> {
        val matching =
            MediaCodecList(MediaCodecList.REGULAR_CODECS)
                .codecInfos
                .filter { info ->
                    !info.isEncoder &&
                        info.supportedTypes.any { it.equals(mimeType, ignoreCase = true) }
                }
        val software = matching.filter { it.isSoftwareOnly }.map { it.name }
        val hardware = matching.filterNot { it.isSoftwareOnly }.map { it.name }
        return (software + hardware).take(MAX_DECODERS_TO_TRY)
    }

    private fun runCodecSession(
        codec: MediaCodec,
        request: ElementaryDecodeRequest,
    ): ByteArray? =
        try {
            val format = buildInputFormat(request)
            codec.configure(format, null, null, 0)
            codec.start()
            queueKeyFrameAndEos(codec, request.frameData)
            pollFirstDecodedFrame(codec, request.boundPx)
        } finally {
            runCatching { codec.stop() }
            runCatching { codec.release() }
        }

    private fun buildInputFormat(request: ElementaryDecodeRequest): MediaFormat {
        val format = MediaFormat.createVideoFormat(request.mimeType, request.width, request.height)
        format.setInteger(
            MediaFormat.KEY_COLOR_FORMAT,
            MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible,
        )
        val configLen = request.codecConfig?.size ?: 0
        format.setInteger(
            MediaFormat.KEY_MAX_INPUT_SIZE,
            max(request.frameData.size + configLen, MIN_INPUT_SIZE),
        )
        val split = splitAnnexBCsd(request.codecConfig, request.mimeType)
        split.csd0?.let { format.setByteBuffer("csd-0", ByteBuffer.wrap(it)) }
        split.csd1?.let { format.setByteBuffer("csd-1", ByteBuffer.wrap(it)) }
        return format
    }

    private fun queueKeyFrameAndEos(
        codec: MediaCodec,
        frameData: ByteArray,
    ) {
        val firstIndex = codec.dequeueInputBuffer(INPUT_TIMEOUT_US)
        val inputBuffer = if (firstIndex >= 0) codec.getInputBuffer(firstIndex) else null
        if (inputBuffer != null) {
            inputBuffer.clear()
            if (inputBuffer.remaining() >= frameData.size) {
                inputBuffer.put(frameData)
                codec.queueInputBuffer(firstIndex, 0, frameData.size, 0L, MediaCodec.BUFFER_FLAG_KEY_FRAME)
                val eosIndex = codec.dequeueInputBuffer(INPUT_TIMEOUT_US)
                if (eosIndex >= 0) {
                    codec.queueInputBuffer(eosIndex, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                }
            }
        }
    }

    private fun pollFirstDecodedFrame(
        codec: MediaCodec,
        boundPx: Int,
    ): ByteArray? {
        val bufferInfo = MediaCodec.BufferInfo()
        var fullRange = false
        var bt709 = false
        var polls = 0
        var result: ByteArray? = null
        while (polls < MAX_OUTPUT_POLLS && result == null) {
            polls++
            val outIndex = codec.dequeueOutputBuffer(bufferInfo, OUTPUT_TIMEOUT_US)
            if (outIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                val outFmt = codec.outputFormat
                fullRange =
                    outFmt.getInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED) ==
                    MediaFormat.COLOR_RANGE_FULL
                bt709 =
                    outFmt.getInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT601_NTSC) ==
                    MediaFormat.COLOR_STANDARD_BT709
            } else if (outIndex >= 0) {
                if (bufferInfo.size > 0) {
                    result = extractPackedFromOutputImage(codec, outIndex, boundPx, fullRange, bt709)
                }
                codec.releaseOutputBuffer(outIndex, false)
                if (result == null && (bufferInfo.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                    break
                }
            }
        }
        return result
    }

    private fun extractPackedFromOutputImage(
        codec: MediaCodec,
        outputIndex: Int,
        boundPx: Int,
        fullRange: Boolean,
        bt709: Boolean,
    ): ByteArray? {
        val image = codec.getOutputImage(outputIndex) ?: return null
        return image.use { frame ->
            buildYuvSpec(frame, fullRange, bt709)?.let { packYuv420Frame(it, boundPx) }
        }
    }
}

internal fun computeScaledThumbnailSize(
    srcWidth: Int,
    srcHeight: Int,
    bound: Int,
): Pair<Int, Int>? =
    if (srcWidth <= 0 || srcHeight <= 0 || bound <= 0) {
        null
    } else {
        val maxSide = max(srcWidth, srcHeight)
        if (maxSide <= bound) {
            srcWidth to srcHeight
        } else {
            val scale = bound.toFloat() / maxSide.toFloat()
            val targetW = (srcWidth * scale).roundToInt().coerceIn(1, bound)
            val targetH = (srcHeight * scale).roundToInt().coerceIn(1, bound)
            targetW to targetH
        }
    }

internal fun splitAnnexBCsd(
    codecConfig: ByteArray?,
    mimeType: String,
): SplitCsd {
    val nonEmpty = codecConfig?.takeIf { it.isNotEmpty() } ?: return SplitCsd(null, null)
    val nals = if (mimeType == MIME_AVC) extractAnnexBNals(nonEmpty) else emptyList()
    val sps = ArrayList<ByteArray>()
    val pps = ArrayList<ByteArray>()
    for (nal in nals) {
        val nalType = nal[0].toInt() and AVC_NAL_TYPE_MASK
        if (nalType == AVC_NAL_SPS) {
            sps.add(nal)
        } else if (nalType == AVC_NAL_PPS) {
            pps.add(nal)
        }
    }
    return if (sps.isNotEmpty() && pps.isNotEmpty()) {
        SplitCsd(joinAnnexB(sps), joinAnnexB(pps))
    } else {
        SplitCsd(nonEmpty, null)
    }
}

internal fun packYuv420Frame(
    spec: YuvFrameSpec,
    boundPx: Int,
): ByteArray? {
    val target = computeScaledThumbnailSize(spec.cropWidth, spec.cropHeight, boundPx) ?: return null
    val targetW = target.first
    val targetH = target.second
    val matrix = selectYuvColorMatrix(spec.fullRange, spec.bt709)
    val pixelBytes = targetW * targetH * RGBA_BYTES_PER_PIXEL
    val out = ByteArray(HEADER_BYTES + pixelBytes)
    val header = ByteBuffer.wrap(out, 0, HEADER_BYTES)
    header.putInt(targetW)
    header.putInt(targetH)
    var dstIdx = HEADER_BYTES
    for (dy in 0 until targetH) {
        val sy = spec.cropTop + (dy * spec.cropHeight) / targetH
        val yRowBase = sy * spec.yRowStride
        val uvRowBase = (sy / 2) * spec.uvRowStride
        for (dx in 0 until targetW) {
            val sx = spec.cropLeft + (dx * spec.cropWidth) / targetW
            val yIdx = yRowBase + sx * spec.yPixelStride
            val uvIdx = uvRowBase + (sx / 2) * spec.uvPixelStride
            writeRgbPixel(
                out = out,
                offset = dstIdx,
                yuv =
                    intArrayOf(
                        byteAt(spec.yBytes, yIdx),
                        byteAt(spec.uBytes, uvIdx),
                        byteAt(spec.vBytes, uvIdx),
                    ),
                matrix = matrix,
            )
            dstIdx += RGBA_BYTES_PER_PIXEL
        }
    }
    return out
}

private fun buildYuvSpec(
    image: Image,
    fullRange: Boolean,
    bt709: Boolean,
): YuvFrameSpec? {
    val planes = image.planes
    val crop = image.cropRect
    val cropW = crop.width().takeIf { it > 0 } ?: image.width
    val cropH = crop.height().takeIf { it > 0 } ?: image.height
    return if (planes.size < START_CODE_SHORT_LEN || cropW <= 0 || cropH <= 0) {
        null
    } else {
        val yPlane = planes[0]
        val uPlane = planes[1]
        val vPlane = planes[2]
        YuvFrameSpec(
            yBytes = readBufferBytes(yPlane.buffer),
            uBytes = readBufferBytes(uPlane.buffer),
            vBytes = readBufferBytes(vPlane.buffer),
            cropLeft = crop.left.coerceAtLeast(0),
            cropTop = crop.top.coerceAtLeast(0),
            cropWidth = cropW,
            cropHeight = cropH,
            yRowStride = yPlane.rowStride,
            yPixelStride = yPlane.pixelStride,
            uvRowStride = uPlane.rowStride,
            uvPixelStride = uPlane.pixelStride,
            fullRange = fullRange,
            bt709 = bt709,
        )
    }
}

private fun readBufferBytes(buffer: ByteBuffer): ByteArray {
    val dup = buffer.duplicate()
    val out = ByteArray(dup.remaining())
    dup.get(out)
    return out
}

private fun byteAt(
    bytes: ByteArray,
    index: Int,
): Int = if (index in bytes.indices) bytes[index].toInt() and BYTE_MASK else 0

private fun selectYuvColorMatrix(
    fullRange: Boolean,
    bt709: Boolean,
): YuvColorMatrix =
    when {
        bt709 && fullRange ->
            YuvColorMatrix(true, BT709_FULL_RV, BT709_FULL_GU, BT709_FULL_GV, BT709_FULL_BU)
        bt709 ->
            YuvColorMatrix(false, BT709_LIMITED_RV, BT709_LIMITED_GU, BT709_LIMITED_GV, BT709_LIMITED_BU)
        fullRange ->
            YuvColorMatrix(true, BT601_FULL_RV, BT601_FULL_GU, BT601_FULL_GV, BT601_FULL_BU)
        else ->
            YuvColorMatrix(false, BT601_LIMITED_RV, BT601_LIMITED_GU, BT601_LIMITED_GV, BT601_LIMITED_BU)
    }

private fun writeRgbPixel(
    out: ByteArray,
    offset: Int,
    yuv: IntArray,
    matrix: YuvColorMatrix,
) {
    val y = yuv[0]
    val du = yuv[1] - HALF_OFFSET
    val dv = yuv[2] - HALF_OFFSET
    val yScaled =
        if (matrix.fullRange) {
            y * FIXED_SCALE
        } else {
            (y - LIMITED_Y_OFFSET).coerceAtLeast(0) * LIMITED_Y_SCALE
        }
    val r = ((yScaled + matrix.rv * dv + FIXED_HALF) shr SHIFT_BITS).coerceIn(0, BYTE_MASK)
    val g = ((yScaled - matrix.gu * du - matrix.gv * dv + FIXED_HALF) shr SHIFT_BITS).coerceIn(0, BYTE_MASK)
    val b = ((yScaled + matrix.bu * du + FIXED_HALF) shr SHIFT_BITS).coerceIn(0, BYTE_MASK)
    out[offset] = r.toByte()
    out[offset + 1] = g.toByte()
    out[offset + 2] = b.toByte()
    out[offset + START_CODE_SHORT_LEN] = OPAQUE_ALPHA
}

private fun extractAnnexBNals(data: ByteArray): List<ByteArray> {
    val starts = ArrayList<Pair<Int, Int>>()
    var i = 0
    while (i + START_CODE_SHORT_LEN <= data.size) {
        val isLong =
            i + START_CODE_LONG_LEN <= data.size &&
                data[i] == 0.toByte() &&
                data[i + 1] == 0.toByte() &&
                data[i + 2] == 0.toByte() &&
                data[i + START_CODE_SHORT_LEN] == 1.toByte()
        val isShort =
            !isLong &&
                data[i] == 0.toByte() &&
                data[i + 1] == 0.toByte() &&
                data[i + 2] == 1.toByte()
        if (isLong) {
            starts.add(i to i + START_CODE_LONG_LEN)
            i += START_CODE_LONG_LEN
        } else if (isShort) {
            starts.add(i to i + START_CODE_SHORT_LEN)
            i += START_CODE_SHORT_LEN
        } else {
            i++
        }
    }
    val nals = ArrayList<ByteArray>(starts.size)
    for (idx in starts.indices) {
        val nalStart = starts[idx].second
        val nalEnd = if (idx + 1 < starts.size) starts[idx + 1].first else data.size
        if (nalEnd > nalStart) {
            nals.add(data.copyOfRange(nalStart, nalEnd))
        }
    }
    return nals
}

private fun joinAnnexB(nals: List<ByteArray>): ByteArray {
    val total = nals.sumOf { START_CODE_LONG_LEN + it.size }
    val out = ByteArray(total)
    var pos = 0
    for (nal in nals) {
        out[pos] = 0
        out[pos + 1] = 0
        out[pos + 2] = 0
        out[pos + START_CODE_SHORT_LEN] = 1
        pos += START_CODE_LONG_LEN
        nal.copyInto(out, pos)
        pos += nal.size
    }
    return out
}
