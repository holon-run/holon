// Generated from docs/website/reference/openapi.json by web-gui/openapi-tools.
// Do not edit by hand. Run `make transport-types` from the repository root.

package run.holon.client.wire.generated.models

import kotlinx.serialization.Serializable

/**
 * An open wire enum. Known values are exposed as constants, while unknown
 * values remain decodable so newer runtimes stay compatible with this client.
 */
@JvmInline
@Serializable
value class OperatorAttentionKind(val value: kotlin.String) {
    override fun toString(): kotlin.String = value

    companion object {
        val waiting_for_operator: OperatorAttentionKind =
            OperatorAttentionKind("waiting_for_operator")

        val blocked: OperatorAttentionKind =
            OperatorAttentionKind("blocked")

        val cleanup_required: OperatorAttentionKind =
            OperatorAttentionKind("cleanup_required")

        val deletion_needs_attention: OperatorAttentionKind =
            OperatorAttentionKind("deletion_needs_attention")

    }
}
