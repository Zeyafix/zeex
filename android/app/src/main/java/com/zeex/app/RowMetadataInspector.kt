package com.zeex.app

import android.app.Activity
import org.json.JSONArray
import org.json.JSONObject
import java.util.TimeZone

internal data class CachedRowMeta(
    val imageWidth: Int?,
    val imageHeight: Int?,
    val videoWidth: Int?,
    val videoHeight: Int?,
    val videoDurationMs: Long?,
    val audioBitrateKbps: Int?,
    val sizeMeta: String?,
    val modifiedMeta: String?,
    val trailingTopMeta: String?,
    val trailingBottomMeta: String?,
    val folderCount: Long?,
    val fileCount: Long?,
    val subtitle: String?,
    val label: String?,
)

internal fun JSONObject.optNonEmptyString(key: String): String? =
    if (isNull(key)) null else optString(key, "").ifEmpty { null }

internal fun JSONObject.optPositiveInt(key: String): Int? = if (isNull(key)) null else optInt(key, 0).takeIf { it > 0 }

internal fun JSONObject.optNonNegativeLong(key: String): Long? =
    if (isNull(key)) null else optLong(key, -1L).takeIf { it >= 0L }

internal fun localTzOffsetSecs(): Int = TimeZone.getDefault().getOffset(System.currentTimeMillis()) / MILLIS_PER_SECOND

private const val MILLIS_PER_SECOND = 1000
private const val MAX_INSPECT_BATCH = 32
private const val LOOKAHEAD_ROWS = 8
private const val MAX_META_CACHE_ENTRIES = 512

internal class RowMetadataInspector(
    private val activity: Activity,
) {
    private var generation = 0
    private val metaCache = LinkedHashMap<String, CachedRowMeta>()
    private val inFlightPaths = HashSet<String>()

    fun cancelInFlight() {
        generation++
        inFlightPaths.clear()
    }

    fun reset() {
        cancelInFlight()
        metaCache.clear()
    }

    fun cachedFor(
        revision: String,
        row: BoundRow,
    ): CachedRowMeta? = metaCache[cacheKey(revision, row)]

    fun schedule(
        entries: Entries?,
        revision: String?,
        first: Int,
        visibleCount: Int,
        currentRevision: () -> String?,
    ) {
        val activeRevision = revision
        val pending =
            if (activeRevision != null && entries != null) {
                collectPending(entries, activeRevision, first, visibleCount + LOOKAHEAD_ROWS)
            } else {
                emptyList()
            }
        if (pending.isEmpty() || activeRevision == null || entries == null) return
        val inspectGen = ++generation
        val pathsArray = JSONArray()
        val batchPaths = HashSet<String>(pending.size)
        for (row in pending) {
            inFlightPaths.add(row.path)
            batchPaths.add(row.path)
            pathsArray.put(row.path)
        }
        val query =
            request("inspect_entries")
                .put("paths", pathsArray)
                .put("tzOffsetSecs", localTzOffsetSecs())
        activity.phone.submit(query) { result ->
            inFlightPaths.removeAll(batchPaths)
            val items =
                if (inspectGen == generation && currentRevision() == activeRevision) {
                    result?.optJSONArray("entries")
                } else {
                    null
                }
            if (items != null) {
                applyResponse(entries, activeRevision, items)
            }
        }
    }

    private fun collectPending(
        entries: Entries,
        revision: String,
        first: Int,
        count: Int,
    ): List<BoundRow> {
        val candidates = entries.sliceRows(first, count)
        val out = ArrayList<BoundRow>()
        for (row in candidates) {
            if (out.size >= MAX_INSPECT_BATCH) break
            val needsVideo = row.inspectableVideo && row.videoWidth == null && row.videoDurationMs == null
            val needsImage = row.inspectableImage && row.imageWidth == null
            val needsAudio = row.inspectableAudio && row.audioBitrateKbps == null
            val needsInspect =
                if (row.folder) {
                    row.folderCount == null
                } else {
                    needsImage || needsVideo || needsAudio
                }
            val alreadyTracked = row.path in inFlightPaths || cacheKey(revision, row) in metaCache
            if (needsInspect && !alreadyTracked) {
                out.add(row)
            }
        }
        return out
    }

    private fun applyResponse(
        entries: Entries,
        revision: String,
        items: JSONArray,
    ) {
        val byPath = HashMap<String, CachedRowMeta>(items.length())
        for (i in 0 until items.length()) {
            val item = items.getJSONObject(i)
            byPath[item.getString("path")] =
                CachedRowMeta(
                    imageWidth = item.optPositiveInt("imageWidth"),
                    imageHeight = item.optPositiveInt("imageHeight"),
                    videoWidth = item.optPositiveInt("videoWidth"),
                    videoHeight = item.optPositiveInt("videoHeight"),
                    videoDurationMs = item.optNonNegativeLong("videoDurationMs"),
                    audioBitrateKbps = item.optPositiveInt("audioBitrateKbps"),
                    sizeMeta = item.optNonEmptyString("sizeMeta"),
                    modifiedMeta = item.optNonEmptyString("modifiedMeta"),
                    trailingTopMeta = item.optNonEmptyString("trailingTopMeta"),
                    trailingBottomMeta = item.optNonEmptyString("trailingBottomMeta"),
                    folderCount = item.optNonNegativeLong("folderCount"),
                    fileCount = item.optNonNegativeLong("fileCount"),
                    subtitle = item.optNonEmptyString("subtitle"),
                    label = item.optNonEmptyString("label"),
                )
        }
        trimCache()
        entries.applyInspected(byPath) { row, meta ->
            metaCache[cacheKey(revision, row)] = meta
        }
    }

    private fun trimCache() {
        while (metaCache.size > MAX_META_CACHE_ENTRIES) {
            val iterator = metaCache.entries.iterator()
            if (!iterator.hasNext()) break
            iterator.next()
            iterator.remove()
        }
    }

    companion object {
        fun cacheKey(
            revision: String,
            row: BoundRow,
        ): String = "$revision|${row.path}|${row.sizeBytes}|${row.modifiedUnixSecs ?: -1L}"
    }
}
