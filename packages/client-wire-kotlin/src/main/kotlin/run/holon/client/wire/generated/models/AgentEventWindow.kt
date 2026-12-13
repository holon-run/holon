// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.
// Do not edit by hand. Run `make transport-types` from the repository root.

package run.holon.client.wire.generated.models

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
data class AgentEventWindow(
    @SerialName("event_head_seq")
    val eventHeadSeq: kotlin.ULong,

    @SerialName("oldest_retained_seq")
    val oldestRetainedSeq: kotlin.ULong,
)
