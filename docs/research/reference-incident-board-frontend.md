# Reference incident board browser page: scoped evidence

Date: 2026-12-26. Code: branch `retention-policy-51` after `ba892fd4`
(fixture page, tests and UI evidence committed locally on that branch).
This is an **optional reference-fixture enhancement**, not a platform
feature. It does not change the platform, SDK, JSON API, or the original
deployed coding-agent trial evidence.

**Scope and provenance [verified].** The original trial's deployed
frontend source and installation are unavailable; this work does not
recover them and is **not original agent-trial evidence**. The original
limitations in [the incident-desk trial report](incident-desk-agent-trial.md)
stand unchanged. Instead, the template-derived reference Application now
has an actual server-rendered browser page at `GET /` for browser
requests (`Accept` naming `text/html`), beside its unchanged JSON routes.
The page renders open incidents, notes, the latest author, bounded Change
history, and HTML forms for adding and editing notes; real headless
Firefox walks it over the disposable local OIDC/HTTPS fixture.

## What was verified

**[verified] Real-browser functional walk** (`browser_reference_incident_board`):

- **Authorized User.** Grace, in `devops` with read Grant on the shared
  `devops` Resource and Application sharing through `devops`, signs in
  through OIDC in real headless Firefox. The deployed `incident-board`
  page shows only open incidents 1 and 3, not the closed incident or
  local test rows, and starts with no notes.
- **Main interaction and persistence.** Grace adds a note through the
  visible add-note form. The page reloads at `/` as a new HTML document,
  shows the note on incident 1 only with author `00u-grace-1906`, and
  persists across reload and a program restart without a second provider
  authorization (the existing browser session remains usable).
- **Edit and history.** Grace edits the note through its prefilled edit
  form. The same note id keeps the updated body; the author remains
  Grace; the opened `<details data-vm-history>` shows the insert and
  update with old/new bodies and User. The deployed `/incidents` JSON and
  `/notes/<id>/history` JSON show the same persisted note and both
  changes; the page and history stay within 320 CSS px.
- **Safe rendering and no script.** A note body containing `<b>literal</b>`,
  `&`, quotes and `<img src=x onerror="...">` appears as literal text. The
  page source contains no injected raw tags, no `img[src=x]` and no
  `b` element from the note; `window.__vmInjected` remains unset. All
  dynamic incident titles, note bodies, author ids, history values,
  truncation text and errors are HTML-escaped in source.
- **Non-shared refusal and no cross-user leak.** Hedy, in `staff` only,
  is refused by the platform with `403` on navigating to the Application;
  the page says it is not shared and discloses none of the incident
  titles, randomized row marker, Grace note body or author, and no
  Application code record exists for her request.
- **Origin and normal form navigation.** Real Firefox form submissions
  pass the existing platform same-origin/`Sec-Fetch` constraints with no
  workaround and land as full HTML documents at `/` with `200` (not JSON).
- **Duplicate and malformed forms.** Duplicate `body` on add, duplicate
  `incidentId` on add, and duplicate `body` on edit each return a `400`
  HTML refusal and leave `/incidents`, note bodies and history unchanged.
- **Mismatching history attribution.** After an outside body change with
  triggers restored atomically, `/incidents` shows the changed body while
  history still shows the older changes; the page renders
  `[data-vm-note-author]` as `Unknown`, never the older author's id.
- **Bounded demo reads and sentinel rows.** With 101 notes across two open
  incidents (50 on incident 3 created first, then 51 on incident 1) and
  one note with 12 changes, the page displays exactly 100 notes in
  incident-id then note-id order, omits the 101st note's body, and
  visibly discloses that further notes are omitted. The long-history
  note displays exactly its 10 newest changes newest-first, omits the
  oldest insert, shows its newest body and Grace as author, and visibly
  discloses that older changes are omitted. Ada's Operation log for the
  page request has exactly 102 entries: 1 shared query, 1 own notes
  query, and **100** `history` operations, each attributed to Grace, the
  `incident-board` Application, actor `user`, `own_database: true`,
  resource null and the same request id; row counts are 99 single-change
  notes and one 11-change sentinel read, proving no history call for the
  omitted note. JSON `/incidents` still returns all 101 notes and JSON
  history returns all 12 changes.

**[verified] Existing JavaScript JSON behavior preserved.** The fixture's
`reference_incident_board_local` tests (8) and setup/materialization tests
(2) pass unchanged: `/` without `text/html` and `/incidents` still return
the same JSON, validation/404/no-grant behavior remains, and no platform or
SDK source changed. The eight-step walk passes with its updated expected
Operation log for the page read (`21` entries total; Hedy's Dashboard-link
request logs `[SharedQuery, OwnQuery, History]`).

**[read from source] Reference fixture implementation.** Only
`blackbox/fixtures/reference/incident-board/src/index.ts` and its
`README.md` changed for the fixture: shared validation/writing helpers
between JSON and form routes, strict duplicate-field form parsing,
server-rendered HTML with `escapeHtml`, bounded notes SQL
(`limit 101`) and history reads (`limit 11` per shown note), and
`authorOf` requiring the newest change to be a row change whose `new` id
and body match the current note before showing its `userId` (otherwise
`Unknown`). The fixture README documents the demo limits and form rules.

## UI/UX evidence

The repository `ui-ux` skill was used for the page review. This is a new
page, so there are **no before artifacts** (none were fabricated); the six
screenshots in [the screenshot folder](../../screenshots/reference-incident-board/README.md)
show the page after adding one note and opening its history, at 320/768/1280
CSS px in light and dark. They were read and compared: the page has one
`<h1>`, clear incident cards, readable note/body/meta hierarchy, visible
labels above fields, no clipped controls, and no horizontal scroll. After
review, the single `main` max width was tightened from 52rem to 40rem so
wide screens do not produce overly long text lines; the committed
screenshots reflect that final width.

**[verified] Measured in real Firefox (both colour schemes):**

| Check | Light | Dark |
|---|---|---|
| Tab reaches every interactive element | 7 steps (summary + 6 controls), 6 wanted | 7 steps, 6 wanted |
| Focus ring | 3px solid, `:focus-visible` on all 7 | 3px solid, `:focus-visible` on all 7 |
| Focus outline contrast against backdrop | ≥ 7.21:1 | ≥ 9.26:1 |
| Minimum text contrast across 16 rendered texts | 7.00:1 (`.lede` muted on page background) | 8.96:1 (`Add note` on primary fill) |
| Field border contrast against surrounding background | ≥ 4.56:1 | ≥ 5.56:1 |
| Button height / textarea height / summary height | 44px / 90px / 32.5px | 44px / 90px / 32.5px |
| 320 CSS px horizontal overflow | none | none |

The full palette pair checks also give text on backgrounds 7.00–16.45:1
(light) and 8.96–15.84:1 (dark); primary button text 7.21:1 light and
8.96:1 dark; secondary border/text ratios meet AA and non-text 3:1. There
are no external assets, no scripts, no motion, and no colour-only status
markers.

**[not verified]** No other browser than headless Firefox was used; no
touch/mobile device, zoom-200 %, forced-colours mode, screen reader, or
production installation was tested. Screenshots cover the populated page
with history open; empty states, error pages and the 100-note truncation
banner were exercised by the tests but not captured visually. The page is
a bounded demo view (100 notes total, 10 newest changes per note), not a
general-purpose incident board, and this remains separate from the
original agent trial.
