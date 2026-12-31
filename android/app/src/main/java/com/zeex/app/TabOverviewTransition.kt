package com.zeex.app

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ValueAnimator
import android.app.Activity
import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.util.AttributeSet
import android.view.View
import android.view.ViewTreeObserver
import android.view.animation.DecelerateInterpolator
import android.widget.GridView
import kotlin.math.roundToInt

private const val PHONE_SMALLEST_WIDTH_DP = 600
private const val TRANSITION_INTERPOLATOR_FACTOR = 2.2f
private const val HALF = 0.5f
private const val MIN_RADIUS_PX = 0.5f
internal const val DEFAULT_TAB_TRANSITION_MS = 190L

internal enum class PreviewContentAnchor {
    TOP_START,
    CENTER,
}

internal data class TransitionBox(
    val left: Float,
    val top: Float,
    val right: Float,
    val bottom: Float,
) {
    val width: Float
        get() = (right - left).coerceAtLeast(0f)

    val height: Float
        get() = (bottom - top).coerceAtLeast(0f)

    val hasArea: Boolean
        get() = width > 0f && height > 0f
}

internal data class TabTransitionGeometry(
    val fromBox: TransitionBox,
    val toBox: TransitionBox,
    val bitmapWidth: Int,
    val bitmapHeight: Int,
    val anchor: PreviewContentAnchor,
    val startCornerRadiusPx: Float,
    val endCornerRadiusPx: Float,
)

internal data class TabTransitionFrame(
    val clipBox: TransitionBox,
    val bitmapBox: TransitionBox,
    val cornerRadiusPx: Float,
)

internal data class TabTransitionSpec(
    val overlayView: TabTransitionOverlayView,
    val bitmap: Bitmap,
    val fromRect: Rect,
    val toRect: Rect,
    val durationMs: Long,
    val startCornerRadiusPx: Float,
    val endCornerRadiusPx: Float,
    val surfaceColor: Int,
    val anchor: PreviewContentAnchor,
)

internal class TabContentRectMemory<T> {
    private val remembered = HashMap<String, T>()
    private var containerWidth = 0
    private var containerHeight = 0

    fun record(
        viewKind: String,
        rect: T,
        width: Int,
        height: Int,
    ) {
        if (width <= 0 || height <= 0) return
        if (width != containerWidth || height != containerHeight) {
            remembered.clear()
            containerWidth = width
            containerHeight = height
        }
        remembered[viewKind] = rect
    }

    fun get(
        viewKind: String,
        width: Int,
        height: Int,
    ): T? {
        if (width != containerWidth || height != containerHeight) {
            remembered.clear()
            containerWidth = width
            containerHeight = height
            return null
        }
        return remembered[viewKind]
    }

    fun clear() {
        remembered.clear()
        containerWidth = 0
        containerHeight = 0
    }
}

internal fun previewAnchorForViewKind(viewKind: String): PreviewContentAnchor =
    if (viewKind == "image") PreviewContentAnchor.CENTER else PreviewContentAnchor.TOP_START

internal fun offsetBoxToContentOrigin(
    viewWindowBox: TransitionBox,
    parentWindowX: Int,
    parentWindowY: Int,
    parentPaddingLeft: Int,
    parentPaddingTop: Int,
): TransitionBox {
    val originX = (parentWindowX + parentPaddingLeft).toFloat()
    val originY = (parentWindowY + parentPaddingTop).toFloat()
    return TransitionBox(
        left = viewWindowBox.left - originX,
        top = viewWindowBox.top - originY,
        right = viewWindowBox.right - originX,
        bottom = viewWindowBox.bottom - originY,
    )
}

internal fun fitPreviewBitmapBox(
    container: TransitionBox,
    bitmapWidth: Int,
    bitmapHeight: Int,
    anchor: PreviewContentAnchor,
): TransitionBox? {
    val invalid = !container.hasArea || bitmapWidth <= 0 || bitmapHeight <= 0
    if (invalid) return null
    val bmpW = bitmapWidth.toFloat()
    val bmpH = bitmapHeight.toFloat()
    val scale = minOf(container.width / bmpW, container.height / bmpH)
    val drawW = (bmpW * scale).coerceAtMost(container.width)
    val drawH = (bmpH * scale).coerceAtMost(container.height)
    val left =
        when (anchor) {
            PreviewContentAnchor.TOP_START -> container.left
            PreviewContentAnchor.CENTER -> container.left + (container.width - drawW) * HALF
        }
    val top =
        when (anchor) {
            PreviewContentAnchor.TOP_START -> container.top
            PreviewContentAnchor.CENTER -> container.top + (container.height - drawH) * HALF
        }
    return TransitionBox(left = left, top = top, right = left + drawW, bottom = top + drawH)
}

internal fun computeTabTransitionFrame(
    geometry: TabTransitionGeometry,
    progress: Float,
): TabTransitionFrame? {
    val t = progress.coerceIn(0f, 1f)
    val clipBox =
        TransitionBox(
            left = geometry.fromBox.left + (geometry.toBox.left - geometry.fromBox.left) * t,
            top = geometry.fromBox.top + (geometry.toBox.top - geometry.fromBox.top) * t,
            right = geometry.fromBox.right + (geometry.toBox.right - geometry.fromBox.right) * t,
            bottom = geometry.fromBox.bottom + (geometry.toBox.bottom - geometry.fromBox.bottom) * t,
        )
    val bitmapBox = fitPreviewBitmapBox(clipBox, geometry.bitmapWidth, geometry.bitmapHeight, geometry.anchor)
    val radius =
        (geometry.startCornerRadiusPx + (geometry.endCornerRadiusPx - geometry.startCornerRadiusPx) * t)
            .coerceAtLeast(0f)
    return bitmapBox?.let { TabTransitionFrame(clipBox = clipBox, bitmapBox = it, cornerRadiusPx = radius) }
}

private fun View.hasArea(): Boolean = width > 0 && height > 0

private fun Rect.hasArea(): Boolean = width() > 0 && height() > 0

internal fun rectInOverlaySpace(
    view: View,
    overlayParent: View,
): Rect? {
    if (!view.hasArea() || !overlayParent.hasArea()) return null
    val viewLoc = IntArray(2)
    val parentLoc = IntArray(2)
    view.getLocationInWindow(viewLoc)
    overlayParent.getLocationInWindow(parentLoc)
    val box =
        offsetBoxToContentOrigin(
            viewWindowBox =
                TransitionBox(
                    left = viewLoc[0].toFloat(),
                    top = viewLoc[1].toFloat(),
                    right = (viewLoc[0] + view.width).toFloat(),
                    bottom = (viewLoc[1] + view.height).toFloat(),
                ),
            parentWindowX = parentLoc[0],
            parentWindowY = parentLoc[1],
            parentPaddingLeft = overlayParent.paddingLeft,
            parentPaddingTop = overlayParent.paddingTop,
        )
    return Rect(
        box.left.roundToInt(),
        box.top.roundToInt(),
        box.right.roundToInt(),
        box.bottom.roundToInt(),
    )
}

internal fun syncOverviewGridColumns(
    activity: Activity,
    grid: GridView,
    gridWidthPx: Int,
) {
    val density =
        activity.resources.displayMetrics.density
            .coerceAtLeast(1f)
    val widthDp =
        if (gridWidthPx > 0) {
            (gridWidthPx / density).roundToInt()
        } else {
            activity.resources.configuration.screenWidthDp
        }
    val config = activity.resources.configuration
    val portraitPhone =
        config.orientation == Configuration.ORIENTATION_PORTRAIT &&
            config.smallestScreenWidthDp < PHONE_SMALLEST_WIDTH_DP
    val desired = tabOverviewColumns(widthDp, portraitPhone)
    if (grid.numColumns != desired) {
        grid.numColumns = desired
    }
}

internal fun scheduleShrinkIntoTile(
    grid: GridView,
    overlayParent: View,
    activeId: String?,
    specFactory: (Rect) -> TabTransitionSpec,
) {
    val observer = grid.viewTreeObserver
    observer.addOnPreDrawListener(
        object : ViewTreeObserver.OnPreDrawListener {
            override fun onPreDraw(): Boolean {
                if (grid.viewTreeObserver.isAlive) {
                    grid.viewTreeObserver.removeOnPreDrawListener(this)
                }
                var targetFrame: View? = null
                if (activeId != null) {
                    for (idx in 0 until grid.childCount) {
                        val child = grid.getChildAt(idx)
                        if (child.tag == activeId) {
                            targetFrame = child.findViewById(R.id.tile_preview_frame)
                            break
                        }
                    }
                }
                val toRect =
                    targetFrame?.let { frame ->
                        rectInOverlaySpace(frame, overlayParent)
                    }
                if (grid.isShown && toRect != null) {
                    val spec = specFactory(toRect)
                    spec.overlayView.start(spec)
                }
                return true
            }
        },
    )
}

class TabTransitionOverlayView(
    context: Context,
    attrs: AttributeSet? = null,
) : View(context, attrs) {
    private val surfacePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.FILL }
    private val bitmapPaint =
        Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
            isDither = true
        }
    private val clipPath = Path()
    private val clipRect = RectF()
    private val dstRect = RectF()
    private val srcRect = Rect()
    private var activeBitmap: Bitmap? = null
    private var activeFrame: TabTransitionFrame? = null
    private var animator: ValueAnimator? = null

    internal fun clear() {
        animator?.removeAllListeners()
        animator?.cancel()
        animator = null
        activeBitmap = null
        activeFrame = null
        visibility = GONE
        invalidate()
    }

    internal fun start(spec: TabTransitionSpec) {
        animator?.removeAllListeners()
        animator?.cancel()
        animator = null
        val animatable = ValueAnimator.areAnimatorsEnabled() && !spec.bitmap.isRecycled
        val rectsValid = spec.fromRect.hasArea() && spec.toRect.hasArea()
        if (!animatable || !rectsValid) {
            clear()
            return
        }
        val geometry =
            TabTransitionGeometry(
                fromBox =
                    TransitionBox(
                        spec.fromRect.left.toFloat(),
                        spec.fromRect.top.toFloat(),
                        spec.fromRect.right.toFloat(),
                        spec.fromRect.bottom.toFloat(),
                    ),
                toBox =
                    TransitionBox(
                        spec.toRect.left.toFloat(),
                        spec.toRect.top.toFloat(),
                        spec.toRect.right.toFloat(),
                        spec.toRect.bottom.toFloat(),
                    ),
                bitmapWidth = spec.bitmap.width,
                bitmapHeight = spec.bitmap.height,
                anchor = spec.anchor,
                startCornerRadiusPx = spec.startCornerRadiusPx,
                endCornerRadiusPx = spec.endCornerRadiusPx,
            )
        val initialFrame = computeTabTransitionFrame(geometry, 0f)
        if (initialFrame == null) {
            clear()
            return
        }
        activeBitmap = spec.bitmap
        surfacePaint.color = spec.surfaceColor
        activeFrame = initialFrame
        visibility = VISIBLE
        invalidate()

        val effectiveDuration = spec.durationMs.coerceAtLeast(DEFAULT_TAB_TRANSITION_MS)
        animator =
            ValueAnimator.ofFloat(0f, 1f).apply {
                duration = effectiveDuration
                interpolator = DecelerateInterpolator(TRANSITION_INTERPOLATOR_FACTOR)
                addUpdateListener { valueAnimator ->
                    val progress = valueAnimator.animatedValue as Float
                    activeFrame = computeTabTransitionFrame(geometry, progress)
                    invalidate()
                }
                addListener(
                    object : AnimatorListenerAdapter() {
                        override fun onAnimationEnd(animation: Animator) {
                            clear()
                        }

                        override fun onAnimationCancel(animation: Animator) {
                            clear()
                        }
                    },
                )
                start()
            }
    }

    override fun onDraw(canvas: Canvas) {
        val bitmap = activeBitmap?.takeUnless(Bitmap::isRecycled) ?: return
        val frame = activeFrame ?: return
        clipRect.set(frame.clipBox.left, frame.clipBox.top, frame.clipBox.right, frame.clipBox.bottom)
        dstRect.set(frame.bitmapBox.left, frame.bitmapBox.top, frame.bitmapBox.right, frame.bitmapBox.bottom)
        srcRect.set(0, 0, bitmap.width, bitmap.height)

        canvas.save()
        if (frame.cornerRadiusPx > MIN_RADIUS_PX) {
            clipPath.reset()
            clipPath.addRoundRect(clipRect, frame.cornerRadiusPx, frame.cornerRadiusPx, Path.Direction.CW)
            canvas.clipPath(clipPath)
        } else {
            canvas.clipRect(clipRect)
        }
        if (surfacePaint.color != Color.TRANSPARENT) {
            canvas.drawRect(clipRect, surfacePaint)
        }
        canvas.drawBitmap(bitmap, srcRect, dstRect, bitmapPaint)
        canvas.restore()
    }
}
