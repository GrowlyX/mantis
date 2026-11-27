# Vendored aisdk 0.6.14

This is aisdk 0.6.14 from crates.io (MIT), with one change: a tool result of the
form `{"$content": [...]}` is sent to Anthropic as that list of content blocks
instead of as a string. Mantis uses it to return rendered views of the model to
the agent. The change is in `src/providers/anthropic/conversions.rs` and
`src/providers/anthropic/client/types.rs`; search for "Mantis patch".

Example and test targets were removed from `Cargo.toml` because their files are
not vendored.
