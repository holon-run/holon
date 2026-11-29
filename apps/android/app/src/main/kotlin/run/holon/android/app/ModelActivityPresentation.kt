package run.holon.android.app

import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.longOrNull
import run.holon.android.sdk.HolonConversationActivity
import run.holon.android.sdk.HolonConversationTurn

internal sealed interface ModelActivityPresentation {
    data class Request(
        val route: String?,
        val status: ModelRequestPresentationStatus,
        val durationMillis: Long?,
        val failureLabel: String?,
    ) : ModelActivityPresentation

    data class Switch(
        val fromRoute: String?,
        val toRoute: String?,
        val reasonLabel: String?,
    ) : ModelActivityPresentation
}

internal enum class ModelRequestPresentationStatus(val label: String, val tone: StatusTone) {
    InFlight("正在请求", StatusTone.Accent),
    Succeeded("成功", StatusTone.Success),
    Failed("失败", StatusTone.Danger),
    Aborted("已取消", StatusTone.Neutral),
    Unfinished("未记录结束状态", StatusTone.Neutral),
    Unknown("状态未知", StatusTone.Neutral);

    val recordsDuration: Boolean get() = this == Succeeded || this == Failed || this == Aborted
}

internal val HolonConversationTurn.hasModelRequestTurnEnd: Boolean
    get() = executionKind == "terminal" || completedAt != null

internal fun modelActivityPresentation(
    activity: HolonConversationActivity,
    turnEnded: Boolean,
): ModelActivityPresentation? {
    val data = activity.raw
    return when (activity.kind) {
        "model_request" -> {
            val status = when (data.modelString("status")) {
                "in_flight" -> if (turnEnded) ModelRequestPresentationStatus.Unfinished else ModelRequestPresentationStatus.InFlight
                "succeeded" -> ModelRequestPresentationStatus.Succeeded
                "failed" -> ModelRequestPresentationStatus.Failed
                "aborted" -> ModelRequestPresentationStatus.Aborted
                "unfinished" -> ModelRequestPresentationStatus.Unfinished
                else -> ModelRequestPresentationStatus.Unknown
            }
            ModelActivityPresentation.Request(
                route = data.modelRoute("model_ref", "provider"),
                status = status,
                durationMillis = if (status.recordsDuration) {
                    (data["duration_ms"] as? JsonPrimitive)?.takeUnless { it.isString }
                        ?.longOrNull?.takeIf { it >= 0 }
                } else null,
                failureLabel = if (status == ModelRequestPresentationStatus.Failed) {
                    when (data.modelString("failure_kind")) {
                        "timeout" -> "请求超时"
                        "connection" -> "连接问题"
                        "credential_refresh_busy" -> "凭据正在刷新"
                        "rate_limited" -> "请求频率受限"
                        "payment_required" -> "额度或付款限制"
                        "server_error" -> "服务提供方错误"
                        "empty_response" -> "提供方返回空响应"
                        "auth_error" -> "身份验证问题"
                        "contract_error" -> "接口契约不匹配"
                        "invalid_response" -> "提供方响应无效"
                        "unsupported_transport" -> "不支持的传输方式"
                        else -> null
                    }
                } else null,
            )
        }
        "model_switch" -> ModelActivityPresentation.Switch(
            fromRoute = data.modelRoute("from_model_ref", "from_provider"),
            toRoute = data.modelRoute("to_model_ref", "to_provider"),
            reasonLabel = when (data.modelString("reason_category")) {
                "quota" -> "额度或付款限制"
                "rate_limited" -> "请求频率受限"
                "auth" -> "身份验证问题"
                "timeout" -> "请求超时"
                "unavailable" -> "服务提供方不可用"
                else -> null
            },
        )
        else -> null
    }
}

private fun JsonObject.modelString(key: String): String? =
    (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull

private val providerIdPattern = Regex("[A-Za-z0-9._-]+")
private val modelRefPattern = Regex("[A-Za-z0-9._:-]+(?:@[A-Za-z0-9._-]+)?(?:/[A-Za-z0-9._:-]+)*")

private fun JsonObject.modelRoute(modelKey: String, providerKey: String): String? {
    val provider = modelString(providerKey)?.takeIf { it.length <= 64 && providerIdPattern.matches(it) }
    val model = modelString(modelKey)?.takeIf { it.length <= 256 && modelRefPattern.matches(it) }
        ?: return provider
    return if (provider == null || model.startsWith("$provider@") || model.startsWith("$provider/")) {
        model
    } else {
        "$provider / $model"
    }
}

internal fun modelDurationText(millis: Long, millisecondUnit: String, secondUnit: String): String {
    if (millis < 1000) return "$millis $millisecondUnit"
    val tenths = millis / 100 + if (millis % 100 >= 50) 1 else 0
    return "${tenths / 10}.${tenths % 10} $secondUnit"
}

private val modelActivityKinds = setOf("model_request", "model_switch")

internal val activityOrder = compareBy<HolonConversationActivity> { it.eventSeq ?: Long.MAX_VALUE }.thenBy { it.id }

/** The Android stream refreshes detail pages; the same-epoch page must not regress a model row. */
internal fun mergeModelActivityPage(
    previous: List<HolonConversationActivity>,
    latest: List<HolonConversationActivity>,
    keepOlder: Boolean,
): List<HolonConversationActivity> {
    val latestIds = latest.mapTo(hashSetOf(), HolonConversationActivity::id)
    val modelRows = mutableMapOf<String, HolonConversationActivity>()
    fun addModelRow(row: HolonConversationActivity, preferOnTie: Boolean) {
        if (row.kind !in modelActivityKinds) return
        val existing = modelRows[row.id]
        val oldRevision = existing?.revision ?: Long.MIN_VALUE
        val revision = row.revision ?: Long.MIN_VALUE
        if (existing == null || revision > oldRevision || (preferOnTie && revision == oldRevision)) {
            modelRows[row.id] = row
        }
    }
    previous.forEach { addModelRow(it, preferOnTie = false) }
    val latestModelIds = hashSetOf<String>()
    latest.forEach { addModelRow(it, preferOnTie = latestModelIds.add(it.id)) }

    val retained = if (keepOlder) previous.filterNot { it.id in latestIds } else emptyList()
    val displayedModels = hashSetOf<String>()
    return (retained + latest).mapNotNull {
        if (it.kind !in modelActivityKinds) it
        else if (displayedModels.add(it.id)) modelRows.getValue(it.id)
        else null
    }.sortedWith(activityOrder)
}

/**
 * A displayed model request can still be pending after the server moved it out of the
 * refreshed tail page, so paged windows must be read again instead of trusting the cache.
 */
internal fun needsOlderActivityRefresh(
    displayed: List<HolonConversationActivity>,
    tailIds: Set<String>,
): Boolean = displayed.any { it.id !in tailIds && it.isPendingModelRequest }

private val pendingModelRequestStatuses = setOf("in_flight", "unfinished")

internal val HolonConversationActivity.isPendingModelRequest: Boolean
    get() = kind == "model_request" && raw.modelString("status") in pendingModelRequestStatuses

/** Rebuilds newest-to-oldest activity windows, keeping the highest revision per model row. */
internal fun mergeActivityWindows(
    windows: List<List<HolonConversationActivity>>,
): List<HolonConversationActivity> {
    val rows = LinkedHashMap<String, HolonConversationActivity>()
    for (window in windows) {
        for (row in window) {
            val existing = rows[row.id]
            if (existing == null) {
                rows[row.id] = row
                continue
            }
            if (row.kind !in modelActivityKinds) continue
            val oldRevision = existing.revision ?: Long.MIN_VALUE
            val revision = row.revision ?: Long.MIN_VALUE
            if (revision > oldRevision) rows[row.id] = row
        }
    }
    return rows.values.sortedWith(activityOrder)
}
