// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.
// Do not edit by hand. Run `make transport-types` from the repository root.

package run.holon.client.wire.generated.models

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
data class AgentLatestBrief(
    @SerialName("brief_id")
    val briefId: kotlin.String,

    @SerialName("created_event_seq")
    val createdEventSeq: kotlin.ULong? = null,

    @SerialName("created_at")
    val createdAt: kotlin.String,

    @SerialName("preview")
    val preview: kotlin.String,
)
