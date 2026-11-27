# Vendored aisdk 0.6.14

This is aisdk 0.6.14 from crates.io (MIT), with three sets of changes. Search for
"Mantis patch" to find each one.

**Tool results can carry pictures.** A tool result of the form
`{"$content": [...]}` is sent to Anthropic as that list of content blocks
instead of as a string. Mantis uses it to return rendered views of the model to
the agent. The change is in `src/providers/anthropic/conversions.rs` and
`src/providers/anthropic/client/types.rs`.

**Streaming works with tools.** Upstream `stream_text` could not be used with
Anthropic tools; Mantis streams every turn, so three faults are fixed:

- `src/providers/anthropic/language_model.rs`: the end of a tool block returned
  `None` from the stream's `scan`, which ended the whole stream, so the call
  was never made. It now emits nothing and keeps reading.
- The same file collected a reply's blocks from a hash map in its own order, so
  a tool call could be recorded ahead of the thinking that led to it. They are
  now taken in the order the model wrote them.
- `src/core/language_model/stream_text.rs`: a reply that ended with nothing in
  it left the loop with no stop reason, and the request was sent again without
  end. It is now reported as a failure.

**A step hook can add a user message.** `LanguageModelOptions::push_user_message`
in `src/core/language_model/mod.rs`, which is how something said while a turn
runs reaches the model at its next step.

Example and test targets were removed from `Cargo.toml` because their files are
not vendored.
