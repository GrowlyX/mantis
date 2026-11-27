# Vendored aisdk 0.6.14

This is aisdk 0.6.14 from crates.io (MIT), with these changes. Search for
"Mantis patch" to find each one.

**Tool results can carry pictures and pages.** A tool result of the form
`{"$content": [...]}` is sent to Anthropic as that list of content blocks
(text, image, document) instead of as a string. Mantis uses it to return
rendered views of the model and pages of PDFs to the agent. aisdk stores every
tool's output as a string, so `tool_result_content` in
`src/providers/anthropic/conversions.rs` reads the string back as JSON to find
`$content`; an earlier version of this patch only looked for a JSON object and
never fired, which sent the pictures as base64 text and filled the context.
Plain results are sent as their own text, not JSON-quoted a second time. The
rest of the change is in `src/providers/anthropic/client/types.rs`.

**A refused request says why.** `src/core/client.rs` reads the body of a
non-success response to a streamed request and puts the API's error message in
the error, so "prompt is too long" or "messages.3: ..." reaches the user instead
of a bare "400 Bad Request".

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
