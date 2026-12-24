---
status: accepted
---

# Builder documentation lives at feature entrypoints

On 2026-12-23 the product owner asked for documentation beside the entry
of the function it describes, using a trait and a macro. This applies to
the [offline Builder reference](https://github.com/Irvingouj/vm-manager/issues/180).

## Decision

Declare each topic at its owning command's entrypoint, beside its argument
type or handler. A macro implements `Documented` for that type. Keep the
topic id, title, summary and body together there. A longer Markdown body
can be included at compile time from beside the owning module.

The reference command collects the typed entries. It owns presentation
and lookup, not the prose. A list of owning types may connect the modules;
do not maintain another list of ids, summaries or starter links. Render
both starter indexes, search, exact lookup and JSON from the same entries.
Check every generated link against the CLI. This leaves command parsing
and dispatch with [clap](0035-the-environment-is-read-once-into-typed-settings.md).
