# OpenCode Go model catalog

Holon models OpenCode Go as one canonical provider with two registered text
transport endpoints. The default endpoint uses OpenAI Chat Completions while
the `messages` endpoint uses Anthropic Messages; models remain addressable as
`opencode-go/<model>`. As of #4754 the repository no longer maintains a
complete static Go model catalog: membership, native limits, and capabilities
come from the official
`GET https://opencode.ai/inference/go/v1/models` listing through the existing
discovery refresh and cache.

Every valid, unique, published ID becomes discovered metadata. A native route
is confirmed only for a declared protocol (`messages`, `responses`, or
`chat-completions`) whose `base_url` matches the registered Go endpoint for
that protocol; protocols are never mixed, and ambiguous or unconfirmed entries
keep membership without default callability. Translated text routes are
reviewed `(model, endpoint)` opt-in pairs — not a membership table — with
their own conservative limits, capability, and cache policy; new or renamed
IDs do not inherit translation permission.
On the `messages` endpoint the shell leaves `supports_reasoning`,
`image_input`, and `reasoning_effort_options` unset so confirmed native
listing facts state them (see the follow-up note in
`opencode-go-full-discovery-membership.md`, #4794).

Retired or renamed IDs are net-deleted from the built-in catalog and routes
with no automatic aliasing or silent redirection. The legacy
`OPENCODE_GO_TEXT_MODELS` membership whitelist and legacy fallback are gone.

Sources:

- <https://opencode.ai/docs/go/>
- <https://opencode.ai/inference/go/v1/models>
- #4754 authoritative spec (issue comment)
