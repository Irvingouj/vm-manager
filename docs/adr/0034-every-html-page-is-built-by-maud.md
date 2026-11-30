---
status: accepted
---

# Every HTML page is built by `maud`, which escapes what it interpolates

Decided by the product owner's goal (one formal mechanism per concern, and a machine check that stops anyone doing it by hand again). The crate and how it is applied below are chosen by the agent.

## Why

Read from the code on 2026-11-30: the program's pages were strings. Each value was escaped by a hand call to `theme::escape`, and a forgotten call was an injection that nothing found. A scan of `crates/vibe/src` (non-test code, comments left out, by a script of the same definition as `blackbox/tests/structure_html.rs`, run on 2026-11-30 at HEAD 112691d and on the working tree) counted 354 string literals that hold an HTML tag in 12 files, and 165 mentions of `escape(` (the calls, and the function's own definition), in `dashboard/pages.rs`, `dashboard/admin_pages.rs`, `oidc/pages.rs`, `tool/local/page.rs`, `theme.rs` and `dashboard/admin.rs`. After: 8 literals in 5 files, none HTML (placeholders such as `<a string>` and `<table>` in a form's shape, a SQL comment and the words the tool prints), and no `escape(`.

## What is decided

- **A page is built by `maud::html!`** (`maud` 0.27, no feature). A page function returns `maud::Markup`; the one place that turns it into a response body is each surface's existing response writer (`dashboard::pages::page`, `oidc::pages::page`, `tool::local::page::page`, `tool::browser::answer`). Text and attribute values are interpolated with `( .. )`, which escapes `&`, `<`, `>` and `"`; an attribute is always in double quotes.
- **`maud::PreEscaped` is for a constant text the program owns, and nothing else**: today the stylesheet `theme::STYLE` (CSS is not markup, and its `>` and `"` must not be escaped) and nothing more. The doctype is maud's own `DOCTYPE`, and the marks (`Icon`, `Mark`, the logo, the chevron) are `<svg>` written in `html!`, not strings. No `PreEscaped(format!(..))`, and none over anything that came from a request, the database or a file. `structure_html.rs` counts each use with its reason and its one argument.
- **`theme::escape` is deleted.** `path_segment` and `query_value` stay (`theme.rs`) and only encode: `maud` escapes an attribute, it does not encode a URL, so a name or a query value in a link is percent-encoded (`percent::encode_segment`) or form-urlencoded first, and then written with `( .. )`.
- **Notices carry their attributes as a type** (`theme::NoticeAttrs`, `Role`): the attribute names are written once, in `theme::notice`, and a caller cannot spell one wrong or pass markup in an attribute.
- **Held by a test**: `blackbox/tests/structure_html.rs` (rule 26) reads the source of `crates/vibe/src` (comments and test modules cut; a file is test code whole only when its parent declares it `#[cfg(test)] mod x;`) and, outside `html!`, fails on: a string literal (normal, raw or byte) that holds `<` followed by an ASCII letter, `/`, `!` or `{`, that ends with `<`, or that writes `<` as `\u{3c}` or `\x3c` (so `"<div{attrs}>"`, `"<{tag}>"`, `"<p"`, `"<li\n"`, `"<iframe src="` and the pieces of a `concat!` are caught), except the counted rows of `ANGLE_LITERALS` (29 files: the placeholders of the program's words, `<name>`, `<hidden>`); `include_str!` or `include_bytes!` of a `.html`, `.htm` or `.svg` file; a character literal `'<'`; an HTML entity written by hand (`&lt;`, `&#39;`, `&#{..}`, `&nbsp;`); `.replace` or `.replacen` of `<`, `>`, `&` or `"` (two counted places double a quote in a SQL identifier); a function named `*escape*`, `*sanitize*`, `esc`, `esc_*` or `encode_html*` but the four named rows of `ESCAPE_NAMED` (terminal and TypeScript text). Anywhere: the identifier `PreEscaped` beyond its counted row (the import and `PreEscaped(STYLE)`), a hand `impl Render for` / `impl maud::Render for`, `render_to` or `Escaper`, a `.0` in the maud homes, `maud` named outside `MAUD_HOMES`, and `text/html` (any case), `application/xhtml` or `TEXT_HTML` outside the counted files that write or read the type. What it does not catch: HTML built in a way that holds no `<` in any literal (a tag assembled from a `char` computed at run time), and a response's body written as a plain `String` with a `text/html` header set by a header name held in another constant; review finds those. Its self-test has a sample for each bypass listed.

## Against the others

| | Compile-time checked | Escapes by default | Files to ship | Cost |
|---|---|---|---|---|
| `maud` 0.27 | the macro is Rust: a typo in a tag or a missing `}` is a compile error, an interpolated value must be `Render` | yes: `( .. )` escapes, `PreEscaped` is the visible exception | none: the templates are in the binary | 3 new packages (`maud`, `maud_macros`, `proc-macro2-diagnostics`); `proc-macro2`, `quote`, `syn`, `itoa` and `version_check` were in `Cargo.lock` already |
| `askama` | yes, from template files at compile time | yes | template files beside the source; a second syntax | more packages (its own parser) |
| `minijinja` / `tera` | no: templates are read and checked at run time | yes (by file extension) | template files, or `include_str!` | a runtime engine and its dependencies |
| By hand (`format!` and `push_str`) | no | no: one forgotten call is an injection | none | what was here: 165 hand calls to keep right |

`maud`'s templates are code, so every rule that holds for code holds for them (a missing variable is an error, a function builds a part of a page, a test calls it). The cost is a new syntax for a reader (`div.card { .. }`), and a page does not read as HTML.

## What bytes changed

What an outsider reads is the same: the same visible text, ids, classes, `data-vm-` attributes, names, values and `href`s, in the same order. What differs, from reading the code and `maud`'s source and not from a run of the black-box tests:

- No whitespace between tags where the old code wrote a newline: after `<!doctype html>`, after `</head>`, after `</header>`. In the local run's pages the newline between the heading and the body is kept by hand, but its simple pages (`not_found`, `misdirected`, `method_not_allowed`, `other_origin`, `unavailable`) lost the newline at the end of their paragraph.
- Attribute order within an element changed in places: a notice now writes `id`, `role`, then the `data-vm-` attributes (before, `data-vm-notice` could come before `role`, and `role` after `data-vm-error`); `aria-invalid` and `aria-describedby` of the filter fields, and `data-vm-disabled` of an Application's element, are written in the order the code lists them. Nothing reads an attribute by its place.
- The doctype is `<!DOCTYPE html>`, not `<!doctype html>` (maud's constant).
- `'` is no longer written `&#39;`: `maud` does not escape it, and it need not be, as every attribute is in double quotes. `<`, `>`, `&` and `"` are escaped as before.
- An attribute that was valueless or conditional is written the same way (`data-vm-disabled` as a flag).
- Each `<svg>` shape is closed (`<path ...></path>`), where the old strings wrote `<path .../>`: in HTML, an unclosed shape in an `<svg>` would swallow the next one.
- The class of an element written as `.a.b` is `a b`, as before.

## What stays, and why

- The words of an error that hold `<name>` (a form's shape in `api/forms.rs`, `tool/local/mod.rs`'s `<table>`) are not HTML. They are the counted rows of `TAG_LITERALS` in `structure_html.rs`.
- No `axum` feature of `maud`: the surfaces answer with `hyper` types, and turning a `Markup` into bytes is one line in each writer.
- The Engine, the runner, `main.rs`, `boundary.rs` and `tool/project_tools.rs` build no HTML (read, `structure_html.rs` passes with no row for them); if one ever does after #100 it is a row in the table, not a hand page.
