package com.zeex.app

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ValueAnimator
import android.app.Activity
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Rect
import android.view.View
import android.view.ViewTreeObserver
import android.view.animation.DecelerateInterpolator
import android.widget.GridView
import android.widget.ImageView
import kotlin.math.roundToInt

private const val PHONE_SMALLEST_WIDTH_DP = 600
private const val TRANSITION_INTERPOLATOR_FACTOR = 2.2f
internal const val DEFAULT_TAB_TRANSITION_MS = 190L

internal data class TabTransitionSpec(
    val snapshotView: ImageView,
    val bitmap: Bitmap,
    val fromRect: Rect,
    val toRect: Rect,
    val durationMs: Long,
    val cornerRadiusPx: Float,
)

private fun View.hasArea(): Boolean = width > 0 && height > 0

private fun Rect.hasArea(): Boolean = width() > 0 && height() > 0

internal fun rectRelativeTo(
    view: View,
    ancestor: View,
): Rect? {
    if (!view.hasArea() || !ancestor.hasArea()) return null
    val viewLoc = IntArray(2)
    val rootLoc = IntArray(2)
    view.getLocationInWindow(viewLoc)
    ancestor.getLocationInWindow(rootLoc)
    val left = viewLoc[0] - rootLoc[0]
    val top = viewLoc[1] - rootLoc[1]
    return Rect(left, top, left + view.width, top + view.height)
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
    rootContainer: View,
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
                        rectRelativeTo(frame, rootContainer)
                    }
                if (grid.isShown && toRect != null) {
                    runTabRectTransition(specFactory(toRect))
                }
                return true
            }
        },
    )
}

internal fun clearTabTransitionSnapshot(view: ImageView) {
    view.animate().setListener(null).cancel()
    view.visibility = View.GONE
    view.setImageBitmap(null)
}

internal fun runTabRectTransition(spec: TabTransitionSpec) {
    val view = spec.snapshotView
    val animatable = ValueAnimator.areAnimatorsEnabled() && !spec.bitmap.isRecycled
    val rectsValid = spec.fromRect.hasArea() && spec.toRect.hasArea()
    if (!animatable || !rectsValid) {
        clearTabTransitionSnapshot(view)
        return
    }
    view.animate().setListener(null).cancel()
    view.setImageBitmap(spec.bitmap)
    view.outlineProvider = roundedClipOutline(spec.cornerRadiusPx)
    view.clipToOutline = true
    val lp = view.layoutParams
    lp.width = spec.fromRect.width()
    lp.height = spec.fromRect.height()
    view.layoutParams = lp
    view.pivotX = 0f
    view.pivotY = 0f
    view.translationX = spec.fromRect.left.toFloat()
    view.translationY = spec.fromRect.top.toFloat()
    view.scaleX = 1f
    view.scaleY = 1f
    view.alpha = 1f
    view.visibility = View.VISIBLE

    val scaleX = spec.toRect.width().toFloat() / spec.fromRect.width().toFloat()
    val scaleY = spec.toRect.height().toFloat() / spec.fromRect.height().toFloat()
    val effectiveDuration = spec.durationMs.coerceAtLeast(DEFAULT_TAB_TRANSITION_MS)
    view
        .animate()
        .translationX(spec.toRect.left.toFloat())
        .translationY(spec.toRect.top.toFloat())
        .scaleX(scaleX)
        .scaleY(scaleY)
        .setDuration(effectiveDuration)
        .setInterpolator(DecelerateInterpolator(TRANSITION_INTERPOLATOR_FACTOR))
        .setListener(
            object : AnimatorListenerAdapter() {
                override fun onAnimationEnd(animation: Animator) {
                    view.animate().setListener(null)
                    view.visibility = View.GONE
                    view.setImageBitmap(null)
                }

                override fun onAnimationCancel(animation: Animator) {
                    view.animate().setListener(null)
                    view.visibility = View.GONE
                    view.setImageBitmap(null)
                }
            },
        ).start()
}
