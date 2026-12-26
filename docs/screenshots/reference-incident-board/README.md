# Reference incident-board browser page screenshots

**New page, no “before” screenshots.** The deployed reference
incident-board had no browser page before this optional reference-fixture
enhancement, so there are no before artifacts to show; only the six
post-change screenshots below exist. This is not the original agent
trial's deployed frontend, which is unavailable.

Captured in the real headless Firefox harness over the disposable local
HTTPS/OIDC site, signed in as the authorized User Grace in `devops`, after
adding one note through the visible form and opening its History
`<details>`. The page is rendered by the deployed reference Application
(`blackbox/fixtures/reference/incident-board/src/index.ts`). The shared
database row marker is a randomized test title.

| Width | Light | Dark |
|---:|---|---|
| 320 CSS px | [board-320-light.png](board-320-light.png) | [board-320-dark.png](board-320-dark.png) |
| 768 CSS px | [board-768-light.png](board-768-light.png) | [board-768-dark.png](board-768-dark.png) |
| 1280 CSS px | [board-1280-light.png](board-1280-light.png) | [board-1280-dark.png](board-1280-dark.png) |

The final screenshots use the tightened `main` max width of 40rem so text
lines stay readable at wide widths. See
[the frontend evidence notes](../../research/reference-incident-board-frontend.md)
for the keyboard/focus and contrast measurements, the automated browser
walk, and its limits.
