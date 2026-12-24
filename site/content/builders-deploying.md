# Deploying

This is step 8 of [Getting started](getting-started/). `vibe versions`, `vibe go-back` and `vibe logs` show the Versions, serve an earlier one again, and show what the Application printed: see [Deploying](builders/commands/#deploying) on The tool's commands.

## Check for shared database changes

Run `vibe drift shop` as a Contributor to see which shared databases have
changed since the serving Version of `shop` was built. A Platform
administrator can run `vibe admin drift` for all Applications, including
disabled ones. Both commands accept `--json`. For the next ten entries,
repeat the command with `--after` and the pair it printed, for example
`--after shop:orders`.

The report uses the last successful pull by any User, including a pull
during deployment. It skips databases with no pull or no build fingerprint.
Contributors need a current Grant on a Resource to see its changes. When
the platform has no saved structure for the build fingerprint, it cannot
tell which objects changed.

Removing a table or column or changing its type is marked breaking.
Additions and changes to constraints, defaults or enum labels are
informational. Each entry shows up to 50 changes and counts the rest.
The breaking warning covers all of them. The report never stops a deploy
or a running Application.
