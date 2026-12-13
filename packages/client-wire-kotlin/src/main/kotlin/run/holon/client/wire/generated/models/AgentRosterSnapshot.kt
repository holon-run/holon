// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.
// Do not edit by hand. Run `make transport-types` from the repository root.

package run.holon.client.wire.generated.models

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
data class AgentRosterSnapshot(
    @SerialName("agents")
    val agents: kotlin.collections.List<AgentRosterEntry>,

    @SerialName("contract_version")
    val contractVersion: kotlin.Int,

    @SerialName("event_log_epoch")
    val eventLogEpoch: kotlin.String,

    @SerialName("runtime_id")
    val runtimeId: kotlin.String,

    @SerialName("visibility_scope_id")
    val visibilityScopeId: kotlin.String,
)
