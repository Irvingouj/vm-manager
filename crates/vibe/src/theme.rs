//! The one theme of every page of the platform's own (CONTRACT.md, "How
//! the pages look"): the Dashboard's, the sign-in address's, the pages an
//! Application's address answers in the platform's name, the local run's,
//! and the page the tool itself serves on the loopback address while it
//! signs in. One identity with the website ("a quiet tool on warm paper",
//! `.claude/skills/ui-ux/THEME.md`, the source of every value here).
//!
//! [`STYLE`] is the stylesheet, written once and never built per request.
//! It names no address (no `url(`, `@import` or `@font-face`): the fonts
//! are the reader's own, and the marks are inline `<svg>` ([`logo`] and the
//! notices' [`Mark`]s), so a page whose policy is `default-src 'none';
//! style-src 'unsafe-inline'` loads nothing. [`page`] writes the shell every
//! page shares: the doctype, `lang="en"`, the viewport and `color-scheme`
//! metas, the one `<style>`, the slim header and the main column or the one
//! centred card.
//!
//! Every page is built by `maud::html!`, which escapes what it interpolates
//! (ADR 0034, rule 26): this module is the one home of the markup the pages
//! share, and [`STYLE`] its one `PreEscaped`. [`own_headers`] gives the
//! platform's own answers their shared security and caching headers.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue, REFERRER_POLICY,
    RETRY_AFTER, X_CONTENT_TYPE_OPTIONS,
};
use hyper::{HeaderMap, Response, StatusCode};
use maud::{DOCTYPE, Markup, PreEscaped, Render, html};

/// The policy every answer of the platform's own carries.
pub const OWN_POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// How long a `503` asks to wait (`Retry-After` is its whole seconds),
/// and so how long a renewal that was not answered is not tried again
/// (crate::oidc::sessions).
pub const RETRY_AFTER_WAIT: Duration = Duration::from_secs(10);

/// `segment` as one path segment of a link: percent-encoded. A name of
/// `[a-z0-9-]` is unchanged. The attribute that holds it is escaped by
/// `maud`; it does not encode a URL, this does.
pub fn path_segment(segment: &str) -> String {
    crate::percent::encode_segment(segment)
}

/// `value` as one query value of a link: form-urlencoded. A name of
/// `[a-z0-9-]` is unchanged.
pub fn query_value(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
}

/// The headers every answer of the platform's own carries.
pub fn own_headers(headers: &mut HeaderMap) {
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(OWN_POLICY),
    );
}

/// One of the program's own answers in plain text: `text` with `status`, as
/// a person reads it, with [`own_headers`].
pub fn own(status: StatusCode, text: &'static str) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from_static(text.as_bytes())));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    own_headers(response.headers_mut());
    response
}

/// A `503` asks to try again: the one `retry-after` of the program's own
/// answers.
pub fn retry_after(headers: &mut HeaderMap) {
    headers.insert(RETRY_AFTER, HeaderValue::from(RETRY_AFTER_WAIT.as_secs()));
}

/// The stylesheet: the tokens of THEME.md for light and for dark, the type
/// scale, the shell and the components (card, buttons, fields, notices,
/// rows of people, identifiers, pills, empty states).
pub const STYLE: &str = r#":root{color-scheme:light dark;
--bg:#f6f3ec;--surface:#fffdf9;--surface-2:#efeadf;--ink:#16140f;--ink-2:#57534e;--ink-3:#6b655c;--line:#d6cfbf;--edge:#8a8377;
--accent:#c2410c;--accent-strong:#9a3412;--on-accent:#fff;--accent-soft:#ffedd5;--accent-soft-ink:#9a3412;
--danger:#b91c1c;--on-danger:#fff;--danger-soft:#fee2e2;--danger-soft-ink:#991b1b;--ok-soft:#dcfce7;--ok-soft-ink:#166534;--warn-soft:#fef9c3;--warn-soft-ink:#854d0e;
--shadow-1:0 1px 2px rgb(22 20 15/.06),0 1px 1px rgb(22 20 15/.04);--shadow-2:0 8px 24px -6px rgb(22 20 15/.14),0 2px 6px -2px rgb(22 20 15/.08);--card-edge:transparent;
--sans:system-ui,-apple-system,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif;
--serif:"Iowan Old Style","Palatino Linotype",Palatino,"Book Antiqua",Georgia,serif;
--mono:ui-monospace,SFMono-Regular,Menlo,Consolas,"Liberation Mono",monospace}
@media (prefers-color-scheme:dark){:root{
--bg:#12110e;--surface:#1c1a16;--surface-2:#27251f;--ink:#ece7dc;--ink-2:#b5ad9c;--ink-3:#9a9282;--line:#34312a;--edge:#7d766a;
--accent:#ff7a3d;--accent-strong:#ff9a66;--on-accent:#16140f;--accent-soft:#3a1d0e;--accent-soft-ink:#ffb38a;
--danger:#fca5a5;--on-danger:#16140f;--danger-soft:#3b1212;--danger-soft-ink:#fecaca;--ok-soft:#0f2a1a;--ok-soft-ink:#bbf7d0;--warn-soft:#2e2607;--warn-soft-ink:#fef08a;
--shadow-1:none;--shadow-2:none;--card-edge:var(--line)}}
*,*::before,*::after{box-sizing:border-box}
html{-webkit-text-size-adjust:100%;text-size-adjust:100%}
body{margin:0;min-height:100vh;background:var(--bg);color:var(--ink);font:400 1rem/1.5rem var(--sans);overflow-wrap:anywhere}
h1,h2,h3,h4,p,ul,ol,form,pre,table{margin:0}
h1{font:600 1.5rem/2rem var(--serif);letter-spacing:-.01em}
h2{font-size:1.25rem;line-height:1.75rem;font-weight:600}
h3{font-size:1.125rem;line-height:1.75rem;font-weight:600}
h4{font-size:1rem;line-height:1.5rem;font-weight:600}
b,strong{font-weight:600}
a{color:var(--accent);text-decoration-thickness:.08em;text-underline-offset:.18em}
a:hover{color:var(--accent-strong)}
:focus-visible{outline:2px solid var(--accent);outline-offset:2px}
code,pre{font-family:var(--mono);font-size:.875em}
code{background:var(--surface-2);padding:.125rem .375rem;border-radius:.375rem}
.over{font-size:.75rem;line-height:1rem;font-weight:600;letter-spacing:.06em;text-transform:uppercase;color:var(--ink-3)}
.soft{color:var(--ink-2)}
.small{font-size:.875rem;line-height:1.25rem}
.vh{position:absolute;width:1px;height:1px;margin:-1px;padding:0;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap;border:0}
.i{width:1.25rem;height:1.25rem;flex:none;fill:none;stroke:currentColor;stroke-width:1.5;stroke-linecap:round;stroke-linejoin:round}
.small .i,.pill .i,.btn.compact .i{width:1rem;height:1rem}
.top{border-bottom:1px solid var(--line)}
.top-in{max-width:56rem;margin:0 auto;padding:.5rem 1rem;display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:.25rem 1rem;min-height:3.75rem}
.brand{display:inline-flex;flex-wrap:wrap;align-items:center;gap:.5rem;min-height:2.75rem;color:var(--ink);text-decoration:none;font:600 1.125rem/1.75rem var(--serif);letter-spacing:-.01em}
/* Leave room for the logo and gap on the name's line. */
.brand>.logo+span{max-width:calc(100% - 1.5rem)}
a.brand:hover{color:var(--ink)}
.logo{width:1rem;height:1rem;flex:none;color:var(--accent)}
.place{font:600 .75rem/1rem var(--sans);letter-spacing:.06em;text-transform:uppercase;color:var(--ink-3);padding-left:.5rem;border-left:1px solid var(--line)}
.place.host{font:400 .875rem/1.25rem var(--mono);letter-spacing:0;text-transform:none;white-space:normal;overflow-wrap:anywhere}
.who{display:flex;align-items:center;gap:.5rem 1rem;margin-left:auto;min-width:0}
.who>.btn{flex:none;white-space:nowrap}
.person{display:flex;flex-direction:column;align-items:flex-end;text-align:right;min-width:0;line-height:1.25rem}
.person .name{font-weight:600;font-size:.875rem}
code.id{background:none;padding:0;border-radius:0;font-size:.875rem;line-height:1.25rem;color:var(--ink-3)}
.person code.id{font-size:.75rem;line-height:1rem}
code.id.as-name{font-size:1em;line-height:inherit;font-weight:600;color:var(--ink);overflow-wrap:anywhere}
.person code.id.as-name{font-size:.875rem;line-height:1.25rem;word-break:break-all}
.column{max-width:56rem;margin:0 auto;padding:2rem 1rem 4rem}
.lone{max-width:32rem;margin:0 auto;padding:clamp(1.5rem,10vh,6rem) 1rem 4rem}
.card{background:var(--surface);border:1px solid var(--card-edge);border-radius:.625rem;box-shadow:var(--shadow-1);padding:1rem}
.lone>.card{box-shadow:var(--shadow-2);padding:1.5rem 1.25rem}
.lone>.card>*+*,.lone form>*+*{margin-top:1rem}
.lone h1+*{margin-top:.75rem}
.lone .aside{margin-top:1.5rem;padding-top:1rem;border-top:1px solid var(--line)}
.state{display:flex;align-items:flex-start;gap:.625rem}
.state>.i{width:1.75rem;height:1.75rem;margin-top:.125rem;stroke-width:1.75}
.state.ok>.i{color:var(--ok-soft-ink)}
.state.err>.i{color:var(--danger)}
.state.warn>.i{color:var(--warn-soft-ink)}
.state.plain>.i{color:var(--ink-2)}
.section{margin-top:2.5rem}
.section>h2+*{margin-top:.75rem}
.section>.help+.rows,.section>.facts+.notice{margin-top:1rem}
.column>.section+details{margin-top:1.5rem}
.lead{color:var(--ink-2);max-width:65ch}
.said code{font-size:1em}
.actions{display:flex;flex-wrap:wrap;align-items:center;gap:.5rem .75rem}
.lone .actions{margin-top:1.5rem}
.btn,button{display:inline-flex;align-items:center;justify-content:center;gap:.5rem;min-height:2.75rem;padding:.5rem 1rem;border:1px solid var(--edge);border-radius:.375rem;background:var(--surface);color:var(--ink);font:600 1rem/1.5rem var(--sans);text-decoration:none;text-align:center;cursor:pointer;transition:background-color .12s,border-color .12s,color .12s}
.btn:hover,button:hover{border-color:var(--ink);color:var(--ink)}
.primary,button.primary{background:var(--accent);border-color:var(--accent);color:var(--on-accent)}
.primary:hover,button.primary:hover{background:var(--accent-strong);border-color:var(--accent-strong);color:var(--on-accent)}
.quiet,button.quiet{background:transparent;border-color:transparent;color:var(--accent);padding-inline:.625rem}
.quiet:hover,button.quiet:hover{background:var(--surface-2);border-color:transparent;color:var(--accent-strong);text-decoration:underline}
.quiet.danger,button.quiet.danger{color:var(--danger)}
.quiet.danger:hover,button.quiet.danger:hover{color:var(--danger)}
.danger-fill,button.danger-fill{background:var(--danger);border-color:var(--danger);color:var(--on-danger)}
.danger-fill:hover,button.danger-fill:hover{background:var(--danger-soft-ink);border-color:var(--danger-soft-ink);color:var(--on-danger)}
.compact{min-height:2.25rem;padding-block:.375rem}
.field+.field{margin-top:1.25rem}
label{display:block;font-weight:600;font-size:1rem;line-height:1.5rem}
.help{margin-top:.25rem;font-size:.875rem;line-height:1.25rem;color:var(--ink-2);max-width:65ch}
.control{position:relative;margin-top:.5rem;width:100%;max-width:24rem}
input[type=text],input[type=datetime-local],select,textarea{display:block;width:100%;min-height:2.75rem;padding:.5rem .75rem;border:1px solid var(--edge);border-radius:.375rem;background:var(--surface);color:var(--ink);font:400 1rem/1.5rem var(--sans)}
select{-webkit-appearance:none;appearance:none;padding-right:2.5rem;cursor:pointer}
.control .chevron{position:absolute;right:.75rem;top:50%;width:1rem;height:1rem;margin-top:-.5rem;color:var(--ink-2);pointer-events:none}
input.code{font-family:var(--mono);letter-spacing:.08em;text-transform:uppercase}
input[aria-invalid=true],textarea[aria-invalid=true]{border-color:var(--danger);border-width:2px}
textarea{min-height:5.25rem;resize:vertical;max-width:100%}
.form-actions{margin-top:1.5rem}
.notice{display:flex;align-items:flex-start;gap:.75rem;padding:.75rem 1rem;border-radius:.375rem;background:var(--accent-soft);color:var(--accent-soft-ink);max-width:65ch}
.field .notice{margin-top:.5rem}
.notice>.ico{flex:none;width:1.25rem;height:1.25rem;margin-top:.125rem}
.notice code{background:none;padding:0;font-size:1em;color:inherit}
.notice strong{color:inherit}
.notice.ok{background:var(--ok-soft);color:var(--ok-soft-ink)}
.notice.error{background:var(--danger-soft);color:var(--danger-soft-ink)}
.notice.warn{background:var(--warn-soft);color:var(--warn-soft-ink)}
.notice.plain{background:var(--surface-2);color:var(--ink)}
.notice a{color:inherit}
.pill{display:inline-flex;align-items:center;gap:.25rem;padding:0 .5rem;border-radius:999px;background:var(--surface-2);color:var(--ink-2);font-size:.75rem;line-height:1.5rem;font-weight:600;white-space:nowrap}
.pill.on{background:var(--accent-soft);color:var(--accent-soft-ink)}
.pill.warn{background:var(--warn-soft);color:var(--warn-soft-ink)}
.pill.err{background:var(--danger-soft);color:var(--danger-soft-ink)}
.pill.ver{font-family:var(--mono);font-weight:400}
.apps{list-style:none;padding:0;display:grid;gap:.75rem}
.group+.group{margin-top:2.5rem}
.group>h2{margin-bottom:.75rem}
.app.card{display:flex;flex-wrap:wrap;align-items:center;gap:.75rem 1.5rem;padding:1rem 1.25rem}
.app .text{flex:1 1 16rem;min-width:0}
.app .text>*+*{margin-top:.25rem}
.app-head{display:flex;flex-wrap:wrap;align-items:center;gap:.25rem .75rem}
.app-head h1{flex:0 1 auto}
.app .desc{color:var(--ink-2)}
a.name{display:inline-block;min-width:1.5rem;color:var(--accent);text-decoration:none}
a.name:hover{text-decoration:underline}
.whole>*+*{margin-top:.75rem}
.whole>.app-head+.desc{margin-top:.5rem}
.whole>.actions{margin-top:1.5rem}
.whole>.section{margin-top:2.5rem}
.address{font-size:.875rem;line-height:1.25rem}
.lockline{display:inline-flex;align-items:flex-start;gap:.5rem;color:var(--ink-2);max-width:65ch}
.lockline>.i{margin-top:.125rem}
.sub{display:flex;flex-wrap:wrap;align-items:baseline;justify-content:space-between;gap:.25rem 1rem;margin-top:1.5rem}
h2+.sub{margin-top:1rem}
.sub+.rows{margin-top:.5rem}
.rows{list-style:none;padding:0;border-top:1px solid var(--line)}
.rows>li{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:.5rem 1rem;padding:.75rem 0;border-bottom:1px solid var(--line)}
.rows .who-is{display:flex;align-items:flex-start;gap:.75rem;min-width:0;flex:1 1 16rem}
.rows .who-is .lines{min-width:0;overflow-wrap:anywhere}
.rows .who-is>.i{margin-top:.125rem;color:var(--ink-3)}
.rows .who-is .lines>*{display:block}
.rows .who-is .name{font-weight:600}
.rows .who-is .more{font-size:.875rem;line-height:1.25rem;color:var(--ink-2)}
.rows .who-is .more code.id{margin-left:.5rem}
.rows .who-is .lines>.unseen{display:flex;align-items:flex-start;gap:.25rem;color:var(--warn-soft-ink);font-size:.875rem;line-height:1.25rem}
.rows form{flex:none;margin-left:auto}
.after{margin-top:.75rem}
.share{margin-top:1.5rem}
table.res{width:100%;border-collapse:collapse;font-size:.875rem;line-height:1.25rem}
.res th{overflow-wrap:normal;white-space:nowrap;text-align:left;font-size:.75rem;line-height:1rem;font-weight:600;letter-spacing:.06em;text-transform:uppercase;color:var(--ink-3);padding:0 .75rem .5rem 0}
.res td{padding:.625rem .75rem .625rem 0;border-top:1px solid var(--line);vertical-align:top}
.res th:last-child,.res td:last-child{padding-right:0}
.res .it{display:flex;align-items:flex-start;gap:.5rem}
.res .it>.i{margin-top:0}
.res .it code{background:none;padding:0;font-size:1em;color:var(--ink);font-weight:600}
.res .ask{margin-top:.25rem;color:var(--ink-2)}
.res .lv{white-space:nowrap}
.res .enough .it>.i{color:var(--ok-soft-ink)}
.res .lower .it>.i,.res .not-registered .it>.i{color:var(--warn-soft-ink)}
.res .none .it>.i{color:var(--danger)}
.res .unknown .it>.i{color:var(--ink-3)}
.empty{padding:2rem 1.25rem;text-align:center;border:1px dashed var(--edge);border-radius:.625rem;color:var(--ink-2)}
.empty>*+*{margin-top:.5rem}
.empty .first{color:var(--ink);font-weight:600}
.column>h1.page-title{margin-bottom:2rem}
.crumbs{margin:-1rem 0 1rem}
.back{margin-left:-.625rem}
.column>.notice{margin-bottom:1.5rem;max-width:none}
.column>h1+.notice{margin-top:1rem}
.pages .next{margin-left:auto}
.pages{display:flex;flex-wrap:wrap;justify-content:space-between;gap:.75rem;margin-top:2rem}
.users{list-style:none;padding:0;display:grid;gap:.75rem}
.users .card{padding:1rem 1.25rem}
.users form{display:flex;flex-wrap:wrap;align-items:center;gap:.75rem 1.5rem}
.users .text{flex:1 1 16rem;min-width:0}
.users .text>*+*{margin-top:.25rem}
.users .user-head{display:flex;flex-wrap:wrap;align-items:center;gap:.25rem .75rem}
.users .name{font-weight:600;font-size:1.125rem;line-height:1.75rem}
.users .ident{font-size:.875rem;line-height:1.25rem;color:var(--ink-2)}
.users .ident code.id{margin-left:.5rem}
.tags{list-style:none;padding:0;display:flex;flex-wrap:wrap;align-items:center;gap:.375rem .5rem;font-size:.875rem;line-height:1.25rem;color:var(--ink-2)}
.tags>li{display:inline-flex;align-items:center;gap:.25rem}
.tags .i{width:1rem;height:1rem;color:var(--ink-3)}
.tags code{background:none;padding:0;font-size:1em;color:var(--ink)}
.facts{display:grid;grid-template-columns:auto 1fr;gap:.25rem .75rem;margin:0;font-size:.875rem;line-height:1.25rem}
.facts dt{color:var(--ink-2)}
.facts dd{margin:0}
.facts dd code{background:none;padding:0;font-size:1em}
.column>.lead+*,.column>.notice+.lead{margin-top:1.5rem}
.column>h1+.lead,.column>h1+.facts{margin-top:.75rem}
.column>.facts+*{margin-top:1.5rem}
.column>pre.message+*{margin-top:1rem}
.signed{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:.5rem 1rem}
.signed p{display:flex;flex-wrap:wrap;align-items:center;gap:.25rem .5rem;min-width:0}
.signed .i{width:1rem;height:1rem;color:var(--ink-3)}
.signed p>code.as-name{flex:1 1 0;min-width:0}
.signed .btn{margin-right:-.625rem}
pre.message{white-space:pre-wrap;padding:.75rem 1rem;border-radius:.375rem;background:var(--surface-2);color:var(--ink);font-size:.875rem;line-height:1.25rem}
details>summary{cursor:pointer;color:var(--accent);min-height:1.5rem}
details[open]>summary{margin-bottom:.5rem}
.admin-link .i{width:1.25rem;height:1.25rem}
.sections{margin:-1rem 0 2rem;border-bottom:1px solid var(--line)}
.sections ul{list-style:none;padding:0;display:flex;flex-wrap:wrap;column-gap:.5rem}
.sections a{display:inline-flex;align-items:center;gap:.5rem;min-height:2.75rem;padding:.5rem .75rem;margin-bottom:-1px;border-bottom:2px solid transparent;color:var(--ink-2);font-weight:600;text-decoration:none}
.sections a:hover{color:var(--ink)}
.sections a .i{color:var(--ink-3)}
.sections a[aria-current=page]{color:var(--ink);border-bottom-color:var(--accent)}
.sections a[aria-current=page] .i{color:var(--accent)}
.legend{display:flex;flex-wrap:wrap;align-items:center;gap:.25rem 1rem;margin-bottom:1rem;font-size:.875rem;line-height:1.25rem;color:var(--ink-2)}
.legend>span{display:inline-flex;align-items:center;gap:.375rem}
.legend .i,.usage .i{width:1rem;height:1rem;color:var(--ink-3)}
.usage{display:flex;align-items:center;gap:1rem;flex:none;font-size:.875rem;line-height:1.25rem;color:var(--ink-2)}
.usage>span{display:inline-flex;align-items:center;gap:.375rem}
.num{font-variant-numeric:tabular-nums;font-weight:600;color:var(--ink)}
.app.card>details{flex:1 0 100%;margin-top:-.25rem}
.app-head h2{font-size:1.125rem;line-height:1.75rem}
.more>summary{display:list-item;min-height:1.5rem;font-size:.875rem;line-height:1.25rem;font-weight:600}
.more[open]>summary{margin-bottom:.75rem}
.more>*+*:not(summary){margin-top:1rem}
.more .rows{margin-top:.5rem}
.more h3.over{margin-top:1.25rem}
.more .facts{max-width:40rem}
.lv-pill{white-space:nowrap;flex:none}
.tags code.lv,.lv-pill{font-family:var(--sans);font-size:.75rem;line-height:1.25rem;font-weight:600;padding:0 .5rem;border-radius:999px;background:var(--surface-2);color:var(--ink-2)}
.usage-line{color:var(--ink-2)}
.usage-line .i{color:var(--ink-3);vertical-align:-.25rem;margin-right:.25rem}
.usage-line .i:not(:first-child){margin-left:.125rem}
.admin-strip{margin-top:1.5rem;padding-top:1rem;border-top:1px solid var(--line);display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:.75rem 1.5rem}
.admin-strip .actions{margin-left:auto}
.admin-strip form{display:inline-flex}
.notice code.id{color:inherit}
.lone .lead+.usage-line{margin-top:.75rem}
.filters{padding:1rem 1.25rem}
.filter-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(18rem,100%),1fr));gap:1rem 1.25rem}
.filter-grid .field+.field{margin-top:0}
.filter-grid .control{max-width:none}
.filter-grid input[type=datetime-local]{padding-inline:.25rem}
.field-error{display:flex;align-items:flex-start;gap:.375rem;margin-top:.5rem;font-size:.875rem;line-height:1.25rem;color:var(--danger)}
.field-error .i{width:1rem;height:1rem;margin-top:.125rem}
.filters .form-actions{display:flex;flex-wrap:wrap;align-items:center;gap:.5rem .75rem;margin-top:1.25rem}
.log{margin-top:2rem}
.log>.over{margin-bottom:.5rem}
.log>.notice{margin-bottom:1rem;max-width:none}
.entries{list-style:none;padding:0;border-top:1px solid var(--line)}
.entry{padding:.75rem 0;border-bottom:1px solid var(--line)}
.entry-line{display:flex;flex-wrap:wrap;align-items:center;gap:.25rem 1rem;font-size:.875rem;line-height:1.25rem}
.entry-line>span{display:inline-flex;align-items:center;gap:.375rem;min-width:0}
.entry-line .i{width:1rem;height:1rem;color:var(--ink-3)}
.entry-line .mark{width:1.25rem;height:1.25rem}
.mark.allowed{color:var(--ok-soft-ink)}
.mark.refused{color:var(--danger)}
.mark.failed{color:var(--warn-soft-ink)}
.mark.unfinished{color:var(--ink-3)}
.entry-line time{font-variant-numeric:tabular-nums;color:var(--ink-2);white-space:nowrap}
.entry-line a{display:inline-flex;align-items:center;min-height:1.5rem;font-weight:600}
.entry-line .soft{color:var(--ink-3)}
.entry-line code{background:none;padding:0;font-size:1em}
.entry-line .reason{color:var(--danger)}
.entry-line .reason.failed{color:var(--warn-soft-ink)}
.entry details{margin-top:.25rem;margin-left:1.625rem}
.entry details>summary{font-size:.875rem;line-height:1.25rem;font-weight:600}
pre.statement{white-space:pre-wrap;overflow-wrap:anywhere;padding:.75rem 1rem;border-radius:.375rem;background:var(--surface-2);color:var(--ink);font-size:.875rem;line-height:1.25rem}
.entry .facts{margin-top:.75rem}
.grants{list-style:none;padding:0;display:flex;flex-wrap:wrap;gap:.5rem 1.25rem}
.grants>li{display:inline-flex;align-items:center;gap:.375rem;min-width:0}
.grants .i{color:var(--ink-3)}
.grants .g{font-weight:600}
.res-card>*+*{margin-top:.75rem}
.res-card h2{display:flex;align-items:center;gap:.5rem;font-size:1.125rem;line-height:1.75rem}
.res-card h2 .i{color:var(--ink-3)}
.res-card h2 code{background:none;padding:0;font-size:1em;font-weight:600}
.res-card .desc{color:var(--ink-2)}
.who-is .lines>.desc{color:var(--ink-2)}
.res-card .more>a{display:inline-flex;align-items:center;gap:.375rem;min-height:1.5rem}
.res-card .more>a .i{width:1rem;height:1rem}
dl.facts.big{font-size:1rem;line-height:1.5rem;gap:.5rem 1.5rem}
dl.facts.big code{overflow-wrap:anywhere}
dl.facts dd .i{width:1rem;height:1rem;vertical-align:-.1875rem;color:var(--ink-3);margin-right:.25rem}
.column>dl.facts+details,.column>details+.lockline{margin-top:1.5rem}
.column>details>summary{font-weight:600}
.lone .confirm>*+*{margin-top:1rem}
code.cmd{white-space:nowrap}
.lone .confirm .actions{margin-top:1.5rem;display:flex;flex-wrap:wrap;align-items:center;gap:.75rem 1rem}
.lone .confirm .actions form{margin:0}
.grants-list>.grant-row{display:grid;grid-template-columns:minmax(0,1fr) 7rem auto;grid-template-areas:"name level revoke" "who level revoke";align-items:center;justify-content:normal;gap:.125rem 1rem}
.grant-name{grid-area:name;display:inline-flex;align-items:flex-start;gap:.5rem;min-width:0}
.grant-name>.i{margin-top:.125rem;color:var(--ink-3)}
.grant-name .g{min-width:0;font-weight:600}
.grant-who{grid-area:who;min-width:0;padding-left:1.75rem;font-size:.875rem;line-height:1.25rem;color:var(--ink-2)}
.grant-who code.id{font-size:inherit;line-height:inherit;color:var(--ink-3)}
.grant-row .lv-pill{grid-area:level;justify-self:start}
.grant-row>.btn{grid-area:revoke;justify-self:end}
.page-details{margin-top:2.5rem}
@media (max-width:39.99rem){
.res thead{position:absolute;width:1px;height:1px;margin:-1px;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap}
.res tr{display:flex;flex-wrap:wrap;column-gap:1rem;border-top:1px solid var(--line);padding:.625rem 0 .625rem 1.75rem}
.res td{border:0;padding:0}
.res td:first-child{flex:1 0 100%;margin-left:-1.75rem}
.res td.lv{color:var(--ink)}
.res td.lv::before{content:attr(data-label) " ";color:var(--ink-2)}
.rows .who-is{flex-basis:auto}
.admin-link .word,.sections a:not([aria-current=page]) .word{position:absolute;width:1px;height:1px;margin:-1px;padding:0;overflow:hidden;clip:rect(0 0 0 0);white-space:nowrap;border:0}
.sections ul{flex-wrap:nowrap}
.sections a{padding-inline:.125rem;white-space:nowrap;font-size:.875rem}
.sections a[aria-current=page]{padding-inline:.125rem}
.filters{padding:0;background:none;border:0;box-shadow:none}
.filter-grid input[type=datetime-local]{letter-spacing:-.03em}
.admin-link{padding-inline:.5rem}
dl.facts.big{grid-template-columns:1fr;gap:0}
dl.facts.big dd+dt{margin-top:.75rem}
.grants-list>.grant-row{grid-template-columns:minmax(0,1fr) auto;grid-template-areas:"name level" "who revoke"}
}
@media (min-width:40rem){
h1{font-size:1.875rem;line-height:2.25rem}
.state>.i{width:2rem;height:2rem}
.top-in{padding-inline:1.5rem}
.column{padding:2.5rem 1.5rem 4rem}
.card{padding:1.25rem}
.app.card,.users .card{padding:1.25rem 1.5rem}
.lone>.card{padding:2rem}
}
@media (min-width:64rem){.top-in{padding-inline:2rem}.column{padding-inline:2rem}}
@media (prefers-reduced-motion:reduce){*,*::before,*::after{transition:none!important;animation:none!important}}
"#;

/// The product's mark: the small vermilion triangle of the website.
pub fn logo() -> Markup {
    html! {
        svg.logo viewBox="0 0 16 16" aria-hidden="true" focusable="false" {
            path d="M1 2h14L8 15z" fill="currentColor" {}
        }
    }
}

/// The chevron drawn over a `<select>` (its own arrow is turned off so that
/// it looks the same in every browser).
pub fn chevron() -> Markup {
    html! {
        svg.chevron viewBox="0 0 16 16" aria-hidden="true" focusable="false" {
            path d="M4 6l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" {}
        }
    }
}

words! {
    /// The mark a notice carries beside its words, so that its kind is never
    /// said by colour alone.
    Mark {
        /// Something was done.
        Ok => "ok",
        /// Something was refused or went wrong.
        Error => "error",
        /// Something to be careful about.
        Warn => "warn",
        /// Something to know.
        Info => "plain",
    }
}

impl Mark {
    /// The notice's inline `<svg>`.
    pub fn svg(self) -> Markup {
        match self {
            Self::Ok => html! {
                svg.ico viewBox="0 0 20 20" aria-hidden="true" focusable="false" {
                    circle cx="10" cy="10" r="8.25" fill="none" stroke="currentColor" stroke-width="1.5" {}
                    path d="M6.5 10.25l2.25 2.25 4.75-5" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" {}
                }
            },
            Self::Error => html! {
                svg.ico viewBox="0 0 20 20" aria-hidden="true" focusable="false" {
                    circle cx="10" cy="10" r="8.25" fill="none" stroke="currentColor" stroke-width="1.5" {}
                    path d="M7.25 7.25l5.5 5.5M12.75 7.25l-5.5 5.5" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" {}
                }
            },
            Self::Warn => html! {
                svg.ico viewBox="0 0 20 20" aria-hidden="true" focusable="false" {
                    path d="M10 2.75l8 14.5H2z" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linejoin="round" {}
                    path d="M10 8v4.25" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" {}
                    circle cx="10" cy="14.75" r="1" fill="currentColor" {}
                }
            },
            Self::Info => html! {
                svg.ico viewBox="0 0 20 20" aria-hidden="true" focusable="false" {
                    circle cx="10" cy="10" r="8.25" fill="none" stroke="currentColor" stroke-width="1.5" {}
                    path d="M10 9v5" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" {}
                    circle cx="10" cy="6.25" r="1" fill="currentColor" {}
                }
            },
        }
    }
}

/// A mark drawn beside words or in their place (rule 2 of the product
/// owner's: an icon before a word). Each is an inline `<svg>` hidden from
/// a screen reader: whoever uses one gives it words, visible or hidden
/// ([`icon`]), so that nothing is said by the drawing alone.
#[derive(Clone, Copy)]
pub enum Icon {
    /// An arrow leaving a box: open it (in its own place).
    Open,
    /// An arrow to the left: back.
    Back,
    /// An arrow to the right: on.
    Forward,
    /// One person.
    Person,
    /// A Group of people.
    Group,
    /// Everyone: a globe.
    Everyone,
    /// A lock: not for you.
    Lock,
    /// A dashed circle: nothing there yet.
    Empty,
    /// A check: enough, done.
    Check,
    /// A triangle with a stroke: careful.
    Warn,
    /// A cross: refused.
    Cross,
    /// A question mark in a circle: not known here.
    Unknown,
    /// Three dots: cannot be told yet.
    Pending,
    /// A clock: later.
    Later,
    /// A window of a terminal: the command-line tool.
    Terminal,
    /// A window: an Application.
    Window,
    /// A door with an arrow leaving it: sign out.
    Leave,
    /// A shield: the pages of Platform administrators.
    Shield,
    /// A pulse: requests.
    Activity,
    /// Lines of a list: the Operation log.
    Log,
    /// A cylinder: a database, a Resource.
    Database,
    /// A sheet with a folded corner: files, a Storage Resource.
    File,
    /// A stack of two boxes: the installation.
    Server,
    /// A circle with a bar across it: stop serving (disable).
    Stop,
    /// A triangle pointing right: serve again (enable).
    Play,
    /// A circle with an arrow leaving it: calls to the outside.
    Outbound,
}

impl Icon {
    /// The drawing's shapes, 20 by 20, in the current colour.
    fn shapes(self) -> Markup {
        match self {
            Self::Open => html! {
                path d="M11.5 3.5h5v5M16.5 3.5L9 11M14.5 11.5v4a1 1 0 0 1-1 1h-9a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1h4" {}
            },
            Self::Back => html! {
                path d="M16 10H4.5M9 5l-5 5 5 5" {}
            },
            Self::Forward => html! {
                path d="M4 10h11.5M11 5l5 5-5 5" {}
            },
            Self::Person => html! {
                circle cx="10" cy="6.5" r="3.25" {}
                path d="M3.5 17c.8-3.3 3.4-5 6.5-5s5.7 1.7 6.5 5" {}
            },
            Self::Group => html! {
                circle cx="7.5" cy="7" r="2.75" {}
                path d="M2 16.5c.6-2.8 2.7-4.25 5.5-4.25s4.9 1.45 5.5 4.25" {}
                circle cx="14" cy="6" r="2.25" {}
                path d="M14.5 10.75c2 .25 3.25 1.5 3.75 3.75" {}
            },
            Self::Everyone => html! {
                circle cx="10" cy="10" r="7.25" {}
                path d="M2.75 10h14.5M10 2.75c2 2.1 3 4.5 3 7.25s-1 5.15-3 7.25c-2-2.1-3-4.5-3-7.25s1-5.15 3-7.25z" {}
            },
            Self::Lock => html! {
                rect x="4" y="9" width="12" height="8.5" rx="1.5" {}
                path d="M7 9V6.5a3 3 0 0 1 6 0V9" {}
            },
            Self::Empty => html! {
                circle cx="10" cy="10" r="6.75" stroke-dasharray="2.6 2.7" {}
            },
            Self::Check => html! {
                circle cx="10" cy="10" r="7.75" {}
                path d="M6.5 10.25l2.25 2.25 4.75-5" {}
            },
            Self::Warn => html! {
                path d="M10 2.75l8 14.5H2z" {}
                path d="M10 8v4.25" {}
                circle cx="10" cy="14.75" r=".6" {}
            },
            Self::Cross => html! {
                circle cx="10" cy="10" r="7.75" {}
                path d="M7.25 7.25l5.5 5.5M12.75 7.25l-5.5 5.5" {}
            },
            Self::Unknown => html! {
                circle cx="10" cy="10" r="7.75" {}
                path d="M7.75 7.75a2.25 2.25 0 1 1 3.1 2.1c-.5.25-.85.7-.85 1.25v.4" {}
                circle cx="10" cy="14" r=".6" {}
            },
            Self::Pending => html! {
                circle cx="10" cy="10" r="7.75" {}
                circle cx="6.5" cy="10" r=".6" {}
                circle cx="10" cy="10" r=".6" {}
                circle cx="13.5" cy="10" r=".6" {}
            },
            Self::Later => html! {
                circle cx="10" cy="10" r="7.75" {}
                path d="M10 6v4.25l2.75 1.75" {}
            },
            Self::Terminal => html! {
                rect x="2.75" y="3.75" width="14.5" height="12.5" rx="1.5" {}
                path d="M6 8l2.5 2L6 12M10.5 12.5H14" {}
            },
            Self::Window => html! {
                rect x="2.75" y="3.75" width="14.5" height="12.5" rx="1.5" {}
                path d="M2.75 7.75h14.5" {}
            },
            Self::Leave => html! {
                path d="M8 3.5H4.5a1 1 0 0 0-1 1v11a1 1 0 0 0 1 1H8M12.5 6.5L16 10l-3.5 3.5M16 10H7.5" {}
            },
            Self::Shield => html! {
                path d="M10 2.5l6 2.25v4.5c0 3.9-2.55 6.9-6 8.25-3.45-1.35-6-4.35-6-8.25v-4.5z" {}
                path d="M7.5 10l1.75 1.75 3.25-3.5" {}
            },
            Self::Activity => html! {
                path d="M2.5 10.5h3l2-5 3.5 9 2-4h4.5" {}
            },
            Self::Log => html! {
                path d="M7.5 5.5h9M7.5 10h9M7.5 14.5h9" {}
                circle cx="4" cy="5.5" r=".6" {}
                circle cx="4" cy="10" r=".6" {}
                circle cx="4" cy="14.5" r=".6" {}
            },
            Self::Database => html! {
                ellipse cx="10" cy="5" rx="6" ry="2.25" {}
                path d="M4 5v10c0 1.25 2.7 2.25 6 2.25s6-1 6-2.25V5M4 10c0 1.25 2.7 2.25 6 2.25s6-1 6-2.25" {}
            },
            Self::File => html! {
                path d="M5 2.75h6l4 4v10.5H5z" {}
                path d="M11 2.75v4h4" {}
            },
            Self::Server => html! {
                rect x="3" y="3.5" width="14" height="5.5" rx="1.25" {}
                rect x="3" y="11" width="14" height="5.5" rx="1.25" {}
                path d="M6 6.25h.01M6 13.75h.01" {}
            },
            Self::Stop => html! {
                circle cx="10" cy="10" r="7.25" {}
                path d="M4.9 15.1L15.1 4.9" {}
            },
            Self::Play => html! {
                path d="M6.5 4.5v11l9-5.5z" {}
            },
            Self::Outbound => html! {
                circle cx="7.5" cy="11.5" r="4.75" {}
                path d="M10.5 8.5l6.5-5.5M12.5 3h4.5v4.5" {}
            },
        }
    }

    /// The drawing as a mark hidden from a screen reader.
    pub fn svg(self) -> Markup {
        html! {
            svg.i viewBox="0 0 20 20" aria-hidden="true" focusable="false" { (self.shapes()) }
        }
    }
}

/// `icon` and its words for a reader who cannot see it, hidden from sight
/// (`words` plain text; empty for a mark whose words are visible beside
/// it).
pub fn icon(icon: Icon, words: &str) -> Markup {
    html! {
        (icon.svg())
        @if !words.is_empty() {
            span.vh { (words) }
        }
    }
}

/// A set's word as a page shows it to a person: its first letter capital
/// (`read` is "Read", `allowed` "Allowed"). The one label of a word, so that
/// a page never spells a set's cases a second time.
pub fn label(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// `icon` as a mark that carries meaning by itself: an image with a name
/// (`role="img"`, `aria-label` of `name`, the platform's own words), with
/// `class` beside `i` for its colour.
pub fn named(icon: Icon, name: &str, class: &str) -> Markup {
    html! {
        svg class={"i " (class)} viewBox="0 0 20 20" role="img" aria-label=(name) focusable="false" {
            (icon.shapes())
        }
    }
}

/// A page's one `<h1>` with the mark of its state before it (`mark`'s
/// colour and drawing), so that the state is seen before it is read:
/// `words` are the title.
pub fn state_title(mark: Mark, icon: Icon, words: impl Render) -> Markup {
    let class = mark.word();
    html! {
        h1 class={"state " (if class == "error" { "err" } else { class })} {
            (icon.svg())
            span { (words) }
        }
    }
}

/// Which family of pages a page is of: what its header says.
#[derive(Clone, Copy)]
pub enum Place<'a> {
    /// The Dashboard: the mark is a link to its list, and the header's
    /// right holds whom it is for (`who`).
    Dashboard { who: &'a Markup },
    /// The sign-in address, and the pages an Application's address answers
    /// in the platform's name: the mark and the name, then which
    /// installation it is (`installation`, its domain) when it is known.
    /// No word of a place: the person may be signing out, or refused an
    /// Application, not signing in.
    SignIn { installation: Option<&'a str> },
    /// The local run (`vibe dev`).
    LocalRun,
    /// The page the tool serves on the loopback address while it signs in.
    Tool,
}

/// How a page's content is laid out.
#[derive(Clone, Copy)]
pub enum Layout {
    /// A column for lists and forms, as wide as reads well.
    Column,
    /// One card, centred: a page that asks or says one thing.
    Card,
}

/// A whole page: `title` is the `<title>`, `main` the content.
pub fn page(title: &str, place: Place<'_>, layout: Layout, main: &Markup) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                meta name="color-scheme" content="light dark";
                title { (title) }
                // The one constant text the program owns that is not
                // markup (rule 26): the stylesheet.
                style { (PreEscaped(STYLE)) }
            }
            body {
                header.top {
                    div.top-in {
                        @match place {
                            Place::Dashboard { who } => {
                                a.brand href="/" {
                                    (logo())
                                    span { "Vibe Manager" }
                                    span.place { "Dashboard" }
                                }
                                (who)
                            }
                            Place::SignIn { installation } => {
                                (brand_text(installation.map(|at| html! { span.place.host { (at) } })))
                            }
                            Place::LocalRun => {
                                (brand_text(Some(html! { span.place { "Local run" } })))
                            }
                            Place::Tool => {
                                (brand_text(Some(html! { span.place { "The tool" } })))
                            }
                        }
                    }
                }
                @match layout {
                    Layout::Column => main.column { (main) },
                    Layout::Card => main.lone { div.card { (main) } },
                }
            }
        }
    }
}

/// The header's mark and name with no link (a page of the sign-in address
/// or of the local run promises its links, and this is none of them), and
/// `place` after them.
fn brand_text(place: Option<Markup>) -> Markup {
    html! {
        span.brand {
            (logo())
            span { "Vibe Manager" }
            @if let Some(place) = place { (place) }
        }
    }
}

words! {
    /// The `role` of a notice.
    Role {
        /// `status`: said politely.
        Status => "status",
        /// `alert`: said at once.
        Alert => "alert",
    }
}

/// The attributes a notice carries beside its class, in the order they are
/// written: all `None` for a notice that has none.
#[derive(Clone, Copy, Default)]
pub struct NoticeAttrs<'a> {
    pub id: Option<&'a str>,
    pub role: Option<Role>,
    /// `data-vm-notice`.
    pub notice: Option<&'a str>,
    /// `data-vm-error`.
    pub error: Option<&'a str>,
    /// `data-vm-unusable`.
    pub unusable: Option<&'a str>,
    /// `data-vm-disabled-notice`, a flag.
    pub disabled_notice: bool,
    /// `data-vm-groups-notice`: the state the person's Groups were read in.
    pub groups_notice: Option<&'a str>,
}

/// A notice: its mark and `words`, in a `<p>` with `attrs`.
pub fn notice(mark: Mark, attrs: NoticeAttrs<'_>, words: impl Render) -> Markup {
    html! {
        p class={"notice " (mark.word())}
            id=[attrs.id]
            role=[attrs.role.map(Role::word)]
            data-vm-notice=[attrs.notice]
            data-vm-error=[attrs.error]
            data-vm-unusable=[attrs.unusable]
            data-vm-disabled-notice[attrs.disabled_notice]
            data-vm-groups-notice=[attrs.groups_notice]
        {
            (mark.svg())
            span { (words) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_segment_is_encoded() {
        assert_eq!(path_segment("my-app-2"), "my-app-2");
        assert_eq!(path_segment("a b/\"<'&"), "a%20b%2F%22%3C%27%26");
    }

    #[test]
    fn a_query_value_is_form_encoded() {
        assert_eq!(query_value("my-app-2"), "my-app-2");
        assert_eq!(query_value("a b/\"<'&"), "a+b%2F%22%3C%27%26");
    }

    #[test]
    fn the_style_names_no_address() {
        let lower = STYLE.to_ascii_lowercase();
        for named in ["url(", "@import", "@font-face", "gradient("] {
            assert!(!lower.contains(named), "the style holds {named}");
        }
    }

    #[test]
    fn a_page_has_one_style_the_metas_lang_and_its_content() {
        let html = page(
            "T",
            Place::SignIn {
                installation: Some("vm.test"),
            },
            Layout::Card,
            &html! { h1 { "T" } },
        )
        .into_string();
        assert_eq!(html.matches("<style>").count(), 1);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<html lang=\"en\">"));
        assert!(html.contains("<meta name=\"color-scheme\" content=\"light dark\">"));
        assert!(html.contains("<meta name=\"viewport\""));
        assert_eq!(html.matches("<h1").count(), 1);
        assert!(
            !html.contains("<a "),
            "a page of the sign-in address links nowhere by itself"
        );
        assert!(html.contains("vm.test"), "it says which installation it is");
    }

    #[test]
    fn a_title_and_an_installation_are_escaped() {
        let html = page(
            "<b>&",
            Place::SignIn {
                installation: Some("\"><i>"),
            },
            Layout::Column,
            &html! {},
        )
        .into_string();
        assert!(html.contains("<title>&lt;b&gt;&amp;</title>"), "{html}");
        assert!(html.contains("&quot;&gt;&lt;i&gt;"), "{html}");
        assert!(!html.contains("<i>") && !html.contains("<b>"), "{html}");
    }

    #[test]
    fn a_named_mark_is_an_image_with_a_name_and_not_hidden() {
        let mark = named(Icon::Check, "Allowed", "mark allowed").into_string();
        assert!(mark.starts_with("<svg class=\"i mark allowed\""));
        assert!(mark.contains("role=\"img\" aria-label=\"Allowed\""));
        assert!(!mark.contains("aria-hidden"));
    }

    #[test]
    fn a_mark_closes_its_shapes() {
        // An unclosed `<path>` in an `<svg>` would swallow the shapes after it.
        let group = Icon::Group.svg().into_string();
        assert_eq!(
            group.matches("<path").count(),
            group.matches("</path>").count()
        );
        assert_eq!(
            group.matches("<circle").count(),
            group.matches("</circle>").count()
        );
    }

    #[test]
    fn a_state_title_is_one_h1_with_its_mark() {
        let title = state_title(Mark::Error, Icon::Cross, "Not changed").into_string();
        assert!(title.starts_with("<h1 class=\"state err\"><svg"));
        assert!(title.ends_with("<span>Not changed</span></h1>"));
        assert!(
            icon(Icon::Lock, "Locked")
                .into_string()
                .contains("<span class=\"vh\">Locked</span>")
        );
        assert_eq!(
            icon(Icon::Lock, "").into_string(),
            Icon::Lock.svg().into_string()
        );
    }

    #[test]
    fn a_notice_writes_only_the_attributes_it_has() {
        let none = notice(Mark::Warn, NoticeAttrs::default(), "x").into_string();
        assert!(none.starts_with("<p class=\"notice warn\"><svg"), "{none}");
        let some = notice(
            Mark::Ok,
            NoticeAttrs {
                role: Some(Role::Status),
                notice: Some("a\"b"),
                ..NoticeAttrs::default()
            },
            "x",
        )
        .into_string();
        assert!(
            some.starts_with(
                "<p class=\"notice ok\" role=\"status\" data-vm-notice=\"a&quot;b\"><svg"
            ),
            "{some}"
        );
    }
}
