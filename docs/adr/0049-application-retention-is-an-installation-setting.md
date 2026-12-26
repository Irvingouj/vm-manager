---
status: accepted
---

# Application retention is an installation setting, fixed at deletion

For [#199](https://github.com/Irvingouj/vm-manager/issues/199), the
product owner decided that Platform administrators can configure the
restoration period for future deletions, defaulting to 30 days, while
existing deadlines stay fixed.

## Decision

- **One period for the installation**, a whole number of days from 1 to
  365, default 30 (the bounds chosen by the agent). It is not a limit of a
  request: it does not travel to an engine process, does not appear in
  `vibe.dev.json`, and has no row in the request-limit table
  ([ADR 0042](0042-limits-are-the-installations-and-are-set-while-it-runs.md)).
- **Kept in the platform database and held in memory**, changed through
  `/v1/retention`, with `vibe retention` to read it and
  `vibe admin retention set|reset` to change it. Only a Platform
  administrator changes it; any signed-in User may read it. The
  installation's page shows it read-only, as it shows the limits. A change
  is a normal administrator write and logs who made it. As with the limits,
  a write whose answer is lost leaves memory as it was until read back.
- **Each deletion stores its own deadline.** A deletion reads the period
  then in force and stores `expires_at` as one timestamp. A later change of
  the setting affects deletions after it and never updates an existing
  `expires_at`, whether the Application is retained, restored or live.
  Restoration and cleanup continue to use the stored deadline.
- **Defaults without a row.** An installation that never set a period (or
  whose period was reset) uses 30 days. The one row is in a new `retention`
  table (platform database step 31), with the setter's user id and time;
  putting it back deletes the row. Existing deployments need no data
  rewrite when that step is applied.
- **Valid days outlive bad attribution.** A row whose `days` is 1 to 365
  keeps that period even when its `set_by` is no valid user id; only the
  attribution is unknown until an administrator rewrites the row. The
  period never silently falls back to 30 on restart and shortens an
  irreversible deletion.

## Consequences

- Operators can adapt retention to their data policy without editing the
  database or restarting the program; a bad value is refused by validation.
- A deletion racing a setting change uses the value its transaction read;
  the 200 answer of a change orders later deletions, not one already under
  way.
- The tool's deletion help and refusal say the 30-day default period (or
  the set period) rather than promising a fixed 30-day deadline; the
  returned `expires_at` remains authoritative.
- Other associated data's expiry and storage policy remains a separate
  product decision (#198).
