package com.zeex.app

import android.animation.ValueAnimator
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Shader
import android.os.SystemClock
import android.view.View
import org.json.JSONObject
import kotlin.math.roundToInt

internal enum class EdgeTapFeedbackKind {
    STEP,
    BOUNDARY,
}

internal data class EdgeTapFeedbackTokens(
    val durationMs: Long = DEFAULT_DURATION_MS,
    val reducedMotionDurationMs: Long = DEFAULT_REDUCED_DURATION_MS,
    val peakMs: Long = DEFAULT_PEAK_MS,
    val stepWashAlphaPermille: Int = DEFAULT_STEP_WASH_PERMILLE,
    val boundaryWashAlphaPermille: Int = DEFAULT_BOUNDARY_WASH_PERMILLE,
    val badgeSurfaceAlphaPermille: Int = DEFAULT_BADGE_SURFACE_PERMILLE,
    val badgeBorderAlphaPermille: Int = DEFAULT_BADGE_BORDER_PERMILLE,
    val badgeSizeDp: Float = DEFAULT_BADGE_SIZE_DP,
    val iconSizeDp: Float = DEFAULT_ICON_SIZE_DP,
    val iconNudgeDp: Float = DEFAULT_ICON_NUDGE_DP,
) {
    companion object {
        private const val DEFAULT_DURATION_MS = 240L
        private const val DEFAULT_REDUCED_DURATION_MS = 170L
        private const val DEFAULT_PEAK_MS = 40L
        private const val DEFAULT_STEP_WASH_PERMILLE = 220
        private const val DEFAULT_BOUNDARY_WASH_PERMILLE = 150
        private const val DEFAULT_BADGE_SURFACE_PERMILLE = 880
        private const val DEFAULT_BADGE_BORDER_PERMILLE = 760
        private const val DEFAULT_BADGE_SIZE_DP = 44f
        private const val DEFAULT_ICON_SIZE_DP = 22f
        private const val DEFAULT_ICON_NUDGE_DP = 6f

        fun from(raw: JSONObject?): EdgeTapFeedbackTokens =
            if (raw == null) {
                EdgeTapFeedbackTokens()
            } else {
                EdgeTapFeedbackTokens(
                    durationMs = raw.optLong("durationMs", DEFAULT_DURATION_MS),
                    reducedMotionDurationMs = raw.optLong("reducedMotionDurationMs", DEFAULT_REDUCED_DURATION_MS),
                    peakMs = raw.optLong("peakMs", DEFAULT_PEAK_MS),
                    stepWashAlphaPermille = raw.optInt("stepWashAlphaPermille", DEFAULT_STEP_WASH_PERMILLE),
                    boundaryWashAlphaPermille = raw.optInt("boundaryWashAlphaPermille", DEFAULT_BOUNDARY_WASH_PERMILLE),
                    badgeSurfaceAlphaPermille = raw.optInt("badgeSurfaceAlphaPermille", DEFAULT_BADGE_SURFACE_PERMILLE),
                    badgeBorderAlphaPermille = raw.optInt("badgeBorderAlphaPermille", DEFAULT_BADGE_BORDER_PERMILLE),
                    badgeSizeDp = raw.optDouble("badgeSizeDp", DEFAULT_BADGE_SIZE_DP.toDouble()).toFloat(),
                    iconSizeDp = raw.optDouble("iconSizeDp", DEFAULT_ICON_SIZE_DP.toDouble()).toFloat(),
                    iconNudgeDp = raw.optDouble("iconNudgeDp", DEFAULT_ICON_NUDGE_DP.toDouble()).toFloat(),
                )
            }
    }
}

internal data class EdgeTapFeedbackSample(
    val direction: String,
    val kind: EdgeTapFeedbackKind,
    val elapsedMs: Long,
    val reducedMotion: Boolean,
    val tapY: Float? = null,
)

internal data class EdgeTapFeedbackFrame(
    val direction: String,
    val kind: EdgeTapFeedbackKind,
    val washAlphaPermille: Int,
    val badgeAlphaPermille: Int,
    val iconOffsetDpTenths: Int,
    val tapY: Float?,
)

internal data class EdgeTapFeedbackGeometry(
    val bandLeft: Float,
    val bandRight: Float,
    val badgeCenterX: Float,
    val badgeCenterY: Float,
    val badgeRadius: Float,
)

internal data class EdgeTapFeedbackViewport(
    val width: Float,
    val height: Float,
    val leftInset: Float,
    val rightInset: Float,
    val minZonePx: Float,
    val badgeSizePx: Float,
)

private const val PERMILLE_MAX = 1000
private const val PERMILLE_HALF = 500
private const val RAMP_START_PERMILLE = 400
private const val RAMP_SPAN_PERMILLE = 600
private const val TENTHS_PER_DP = 10
private const val HALF_DIVISOR = 2f
private const val EDGE_ZONE_FRACTION_FEEDBACK = 0.22f
private const val EDGE_ZONE_MAX_FRACTION_FEEDBACK = 0.33f
private const val BADGE_RADIUS_ZONE_LIMIT = 0.45f
private const val BADGE_BAND_OFFSET_FRACTION = 0.42f
private const val BADGE_EDGE_PAD_FACTOR = 0.35f
private const val ALPHA_MAX = 255
private const val BORDER_STROKE_DP = 1.5f
private const val ICON_STROKE_WIDTH = 2.2f
private const val STOP_BAR_TOP_ICON = 6f
private const val STOP_BAR_BOTTOM_ICON = 18f
private const val STOP_BAR_LEFT_ICON = 6f
private const val STOP_BAR_RIGHT_ICON = 18f

internal fun resolveEdgeTapFeedbackKind(
    siblings: ImageSiblingState?,
    direction: String,
    hasPendingSteps: Boolean,
): EdgeTapFeedbackKind {
    val hasNeighbor =
        if (hasPendingSteps || siblings == null) {
            true
        } else if (direction == "previous") {
            siblings.previousPath != null
        } else {
            siblings.nextPath != null
        }
    return if (hasNeighbor) EdgeTapFeedbackKind.STEP else EdgeTapFeedbackKind.BOUNDARY
}

internal fun evaluateEdgeTapFeedback(
    sample: EdgeTapFeedbackSample,
    tokens: EdgeTapFeedbackTokens,
): EdgeTapFeedbackFrame? {
    val duration = if (sample.reducedMotion) tokens.reducedMotionDurationMs else tokens.durationMs
    val maxWash =
        if (sample.kind == EdgeTapFeedbackKind.STEP) {
            tokens.stepWashAlphaPermille
        } else {
            tokens.boundaryWashAlphaPermille
        }
    return when {
        duration <= 0L || sample.elapsedMs < 0L || sample.elapsedMs >= duration -> null
        sample.reducedMotion ->
            EdgeTapFeedbackFrame(
                direction = sample.direction,
                kind = sample.kind,
                washAlphaPermille = maxWash,
                badgeAlphaPermille = PERMILLE_MAX,
                iconOffsetDpTenths = 0,
                tapY = sample.tapY,
            )
        else -> {
            val peak = tokens.peakMs.coerceIn(1L, (duration - 1L).coerceAtLeast(1L))
            val intensity = computeAnimatedIntensity(sample.elapsedMs, duration, peak)
            val washAlpha = ((maxWash.toLong() * intensity + PERMILLE_HALF) / PERMILLE_MAX).toInt()
            val offsetTenths = computeIconOffsetTenths(sample, duration, peak, tokens.iconNudgeDp)
            EdgeTapFeedbackFrame(
                direction = sample.direction,
                kind = sample.kind,
                washAlphaPermille = washAlpha,
                badgeAlphaPermille = intensity,
                iconOffsetDpTenths = offsetTenths,
                tapY = sample.tapY,
            )
        }
    }
}

private fun computeAnimatedIntensity(
    elapsedMs: Long,
    duration: Long,
    peak: Long,
): Int =
    if (elapsedMs < peak) {
        (RAMP_START_PERMILLE + (elapsedMs * RAMP_SPAN_PERMILLE) / peak)
            .toInt()
            .coerceIn(0, PERMILLE_MAX)
    } else {
        val fadeSpan = (duration - peak).coerceAtLeast(1L)
        val remaining = (duration - elapsedMs).coerceAtLeast(0L)
        val linear = (remaining * PERMILLE_MAX) / fadeSpan
        ((linear * linear) / PERMILLE_MAX).toInt().coerceIn(0, PERMILLE_MAX)
    }

private fun computeIconOffsetTenths(
    sample: EdgeTapFeedbackSample,
    duration: Long,
    peak: Long,
    iconNudgeDp: Float,
): Int {
    val sign = if (sample.direction == "previous") -1 else 1
    val maxTenths = (iconNudgeDp * TENTHS_PER_DP).roundToInt().coerceAtLeast(0).toLong()
    val magnitude =
        if (sample.kind == EdgeTapFeedbackKind.STEP) {
            (sample.elapsedMs * maxTenths) / duration
        } else {
            val half = maxTenths / 2L
            if (sample.elapsedMs < peak) {
                (sample.elapsedMs * half) / peak
            } else {
                val fadeSpan = (duration - peak).coerceAtLeast(1L)
                val remaining = (duration - sample.elapsedMs).coerceAtLeast(0L)
                (remaining * half) / fadeSpan
            }
        }
    return magnitude.toInt() * sign
}

internal fun computeEdgeTapFeedbackGeometry(
    viewport: EdgeTapFeedbackViewport,
    direction: String,
    tapY: Float?,
): EdgeTapFeedbackGeometry? {
    val leftSafe = viewport.leftInset.coerceAtLeast(0f)
    val rightSafe = viewport.rightInset.coerceAtLeast(0f)
    val usable = viewport.width - leftSafe - rightSafe
    val validDims = viewport.width > 0f && viewport.height > 0f && viewport.badgeSizePx > 0f
    val zoneWidth =
        if (validDims && usable > 0f) {
            (usable * EDGE_ZONE_FRACTION_FEEDBACK)
                .coerceAtLeast(viewport.minZonePx.coerceAtLeast(0f))
                .coerceAtMost(usable * EDGE_ZONE_MAX_FRACTION_FEEDBACK)
        } else {
            0f
        }
    return if (zoneWidth <= 0f) {
        null
    } else {
        val bandLeft = if (direction == "previous") leftSafe else viewport.width - rightSafe - zoneWidth
        val bandRight = if (direction == "previous") leftSafe + zoneWidth else viewport.width - rightSafe
        val badgeRadius =
            (viewport.badgeSizePx / HALF_DIVISOR)
                .coerceAtMost(zoneWidth * BADGE_RADIUS_ZONE_LIMIT)
                .coerceAtMost(viewport.height * BADGE_RADIUS_ZONE_LIMIT)
        val bandSpan = (bandRight - bandLeft).coerceAtLeast(1f)
        val preferredX =
            if (direction == "previous") {
                bandLeft + bandSpan * BADGE_BAND_OFFSET_FRACTION
            } else {
                bandRight - bandSpan * BADGE_BAND_OFFSET_FRACTION
            }
        val badgeCenterX = preferredX.coerceIn(bandLeft + badgeRadius, bandRight - badgeRadius)
        val edgePad = badgeRadius + viewport.badgeSizePx * BADGE_EDGE_PAD_FACTOR
        val preferredY = tapY?.takeIf { it.isFinite() } ?: (viewport.height / HALF_DIVISOR)
        val badgeCenterY =
            if (viewport.height > edgePad * HALF_DIVISOR) {
                preferredY.coerceIn(edgePad, viewport.height - edgePad)
            } else {
                viewport.height / HALF_DIVISOR
            }
        EdgeTapFeedbackGeometry(
            bandLeft = bandLeft,
            bandRight = bandRight,
            badgeCenterX = badgeCenterX,
            badgeCenterY = badgeCenterY,
            badgeRadius = badgeRadius,
        )
    }
}

internal class EdgeTapFeedbackController {
    private var direction: String? = null
    private var kind: EdgeTapFeedbackKind = EdgeTapFeedbackKind.STEP
    private var startedAtMs: Long = 0L
    private var tapY: Float? = null
    private var reducedMotion: Boolean = false

    fun trigger(
        direction: String,
        kind: EdgeTapFeedbackKind,
        startedAtMs: Long,
        tapY: Float?,
        reducedMotion: Boolean,
    ) {
        this.direction = direction
        this.kind = kind
        this.startedAtMs = startedAtMs
        this.tapY = tapY
        this.reducedMotion = reducedMotion
    }

    fun clear() {
        direction = null
        tapY = null
    }

    fun evaluate(
        nowMs: Long,
        tokens: EdgeTapFeedbackTokens,
    ): EdgeTapFeedbackFrame? {
        val activeDirection = direction ?: return null
        val frame =
            evaluateEdgeTapFeedback(
                sample =
                    EdgeTapFeedbackSample(
                        direction = activeDirection,
                        kind = kind,
                        elapsedMs = (nowMs - startedAtMs).coerceAtLeast(0L),
                        reducedMotion = reducedMotion,
                        tapY = tapY,
                    ),
                tokens = tokens,
            )
        if (frame == null) {
            clear()
        }
        return frame
    }
}

private fun applyPermilleAlpha(
    rgbColor: Int,
    alphaPermille: Int,
): Int {
    val alpha =
        ((alphaPermille.coerceIn(0, PERMILLE_MAX) * ALPHA_MAX + PERMILLE_HALF) / PERMILLE_MAX)
            .coerceIn(0, ALPHA_MAX)
    return Color.argb(alpha, Color.red(rgbColor), Color.green(rgbColor), Color.blue(rgbColor))
}

internal class EdgeTapFeedbackRenderer {
    private val washPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.FILL }
    private val strokePaint =
        Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
        }

    fun draw(
        canvas: Canvas,
        viewport: EdgeTapFeedbackViewport,
        style: RowStyle,
        frame: EdgeTapFeedbackFrame,
    ) {
        val geometry = computeEdgeTapFeedbackGeometry(viewport, frame.direction, frame.tapY) ?: return
        val edgeColor = if (frame.kind == EdgeTapFeedbackKind.STEP) style.action else style.muted
        drawEdgeWash(canvas, viewport.height, geometry, frame, edgeColor)
        drawBadge(canvas, style, geometry, frame, edgeColor)
    }

    private fun drawEdgeWash(
        canvas: Canvas,
        height: Float,
        geometry: EdgeTapFeedbackGeometry,
        frame: EdgeTapFeedbackFrame,
        edgeColor: Int,
    ) {
        val startX = if (frame.direction == "previous") geometry.bandLeft else geometry.bandRight
        val endX = if (frame.direction == "previous") geometry.bandRight else geometry.bandLeft
        val edgeArgb = applyPermilleAlpha(edgeColor, frame.washAlphaPermille)
        val clearArgb = applyPermilleAlpha(edgeColor, 0)
        washPaint.shader = LinearGradient(startX, 0f, endX, 0f, edgeArgb, clearArgb, Shader.TileMode.CLAMP)
        canvas.drawRect(geometry.bandLeft, 0f, geometry.bandRight, height, washPaint)
        washPaint.shader = null
    }

    private fun drawBadge(
        canvas: Canvas,
        style: RowStyle,
        geometry: EdgeTapFeedbackGeometry,
        frame: EdgeTapFeedbackFrame,
        edgeColor: Int,
    ) {
        val tokens = style.edgeFeedback
        val surfacePermille = (tokens.badgeSurfaceAlphaPermille * frame.badgeAlphaPermille) / PERMILLE_MAX
        val borderPermille = (tokens.badgeBorderAlphaPermille * frame.badgeAlphaPermille) / PERMILLE_MAX
        fillPaint.color = applyPermilleAlpha(style.surface, surfacePermille)
        canvas.drawCircle(geometry.badgeCenterX, geometry.badgeCenterY, geometry.badgeRadius, fillPaint)

        strokePaint.color = applyPermilleAlpha(edgeColor, borderPermille)
        strokePaint.strokeWidth = BORDER_STROKE_DP * style.density
        canvas.drawCircle(geometry.badgeCenterX, geometry.badgeCenterY, geometry.badgeRadius, strokePaint)

        drawBadgeIcon(canvas, style, geometry, frame, edgeColor)
    }

    private fun drawBadgeIcon(
        canvas: Canvas,
        style: RowStyle,
        geometry: EdgeTapFeedbackGeometry,
        frame: EdgeTapFeedbackFrame,
        edgeColor: Int,
    ) {
        val iconKey = if (frame.direction == "previous") "chevron_left" else "chevron_right"
        val strokes = style.actionIcons[iconKey].orEmpty()
        val iconPx = style.edgeFeedback.iconSizeDp * style.density
        val scale = iconPx / style.icon
        val half = style.icon / HALF_DIVISOR
        val offsetPx = (frame.iconOffsetDpTenths.toFloat() / TENTHS_PER_DP) * style.density
        canvas.save()
        canvas.translate(geometry.badgeCenterX + offsetPx, geometry.badgeCenterY)
        canvas.scale(scale, scale)
        canvas.translate(-half, -half)
        strokePaint.color = applyPermilleAlpha(edgeColor, frame.badgeAlphaPermille)
        strokePaint.strokeWidth = ICON_STROKE_WIDTH
        for (path in strokes) {
            canvas.drawPath(path, strokePaint)
        }
        if (frame.kind == EdgeTapFeedbackKind.BOUNDARY) {
            val barX = if (frame.direction == "previous") STOP_BAR_LEFT_ICON else STOP_BAR_RIGHT_ICON
            canvas.drawLine(barX, STOP_BAR_TOP_ICON, barX, STOP_BAR_BOTTOM_ICON, strokePaint)
        }
        canvas.restore()
    }
}

internal class EdgeTapFeedbackHost(
    private val view: View,
) {
    private val controller = EdgeTapFeedbackController()
    private val renderer = EdgeTapFeedbackRenderer()
    private val tick = Runnable { view.invalidate() }
    var style: RowStyle? = null

    fun show(
        direction: String,
        kind: EdgeTapFeedbackKind,
        tapY: Float?,
    ) {
        val reducedMotion = !ValueAnimator.areAnimatorsEnabled()
        controller.trigger(
            direction = direction,
            kind = kind,
            startedAtMs = SystemClock.uptimeMillis(),
            tapY = tapY,
            reducedMotion = reducedMotion,
        )
        view.removeCallbacks(tick)
        view.invalidate()
        view.postOnAnimation(tick)
    }

    fun clear() {
        controller.clear()
        view.removeCallbacks(tick)
        view.invalidate()
    }

    fun draw(
        canvas: Canvas,
        gestureInsets: Pair<Int, Int>,
    ) {
        val activeStyle = style ?: return
        val frame = controller.evaluate(SystemClock.uptimeMillis(), activeStyle.edgeFeedback) ?: return
        val viewport =
            EdgeTapFeedbackViewport(
                width = view.width.toFloat(),
                height = view.height.toFloat(),
                leftInset = gestureInsets.first.toFloat(),
                rightInset = gestureInsets.second.toFloat(),
                minZonePx = view.resources.getDimensionPixelSize(R.dimen.target).toFloat(),
                badgeSizePx = activeStyle.edgeFeedback.badgeSizeDp * activeStyle.density,
            )
        renderer.draw(canvas, viewport, activeStyle, frame)
        view.removeCallbacks(tick)
        view.postOnAnimation(tick)
    }
}
