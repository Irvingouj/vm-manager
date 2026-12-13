---
status: accepted
---

# OIDC is a connection made from the tool, and the platform's secrets are sealed under a key given at install

The spec has a Platform administrator connect OIDC sign-in "through the command-line tool", authorized by a one-time setup credential because nobody can sign in before it is done (demonstration step 2; the ticket "The tool signs in through the browser; Platform administrators come from the directory"). The ticket "OIDC sign-in and per-subdomain sessions" had instead taken the issuer and the client id as options of `vibe serve` and the client secret from its environment, and had sealed refresh tokens under a key derived from that client secret. That was the building agent's default, made before this ticket was read closely; it does not fit the spec, and this ADR replaces it. Decided by the driving session on 2026-11-17 while writing the contract of the second ticket; the product owner may overrule it.

## The decision

**OIDC is a connection kept in the platform database.** A Platform administrator makes it with `vibe admin connect-oidc` (`PUT /v1/oidc`): the issuer, the client id, the client secret, the Groups claim, the scopes and the administrators' Group. It takes effect in the running program. `vibe serve` has no option for any of them. The platform asks the issuer for its configuration before it takes a connection, so a mistyped issuer is refused instead of locking everyone out.

**The first connection is made with a setup credential.** `vibe setup`, run beside the platform database by whoever installs, prints it once; the database keeps its digest. It is good for a day and for one connection, and ends when that is made. It is also the way back in when a connection turned out wrong: whoever holds the platform database's address is the installation's owner anyway.

**One key, given at install, seals every secret the platform keeps.** `VIBE_SECRET_KEY` (32 random bytes) is in the environment of `vibe serve` and never in the platform database. The client secret, refresh tokens and the `state` of sign-ins under way are sealed with AES-256-GCM under keys derived from it, one for each use. The ticket on Resources in full seals Resources' credentials under the same key. A dump of the platform database then holds no secret that can be used, which a client secret stored beside the tokens it protects could not give.

**The stand-in keeps the start-up options.** `--stand-in-sign-in` and `--administrators-group` stay options of `vibe serve` for tests and the local run, and cannot be used on a platform database that holds a connection.

## Considered Options

- **Keep the options of `vibe serve` and add nothing.** Simplest, and usual for self-hosted software. Rejected because the spec asks for the command, and because a connection changed by restarting with other options cannot be checked against the provider before it takes effect.
- **Both the options and the command.** Rejected: two ways to state one thing, and a rule needed for which wins.
- **The command stores everything but the client secret, which stays in the program's environment.** Keeps the secret out of the database without a new key. Rejected: connecting would take a command and a restart with a changed environment, and the ticket on Resources in full needs "a key that is not in the database" for Resources' credentials anyway.
- **The setup credential printed by `vibe serve` at its first start.** Rejected: a credential in the program's log, which every other rule keeps free of secrets, and no way to make another when it is lost.

## Consequences

- An installation needs `VIBE_SECRET_KEY` before OIDC can be connected. Losing it means connecting again (with `vibe setup`), and every session and tool credential ends at its next renewal.
- Changing the client secret at the provider is one command and ends no session.
- The harness of the black-box tests connects OIDC the way an administrator does.

## Recovering a connection and its sign-ins, 2026-12-13

Chosen by the agent for [Recover sign-in authority after an interrupted connection or binding](https://github.com/Irvingouj/vm-manager/issues/168). A connection change owns its commit as in ADR 0045. A confirmed change publishes the settings and any Platform administrator additions together before answering. A lost reply makes the affected decisions unknown. A known refusal leaves the previous connection in use.

Until recovery identifies the provider, starting a new sign-in returns `503`. The installation facts shared by the API and Dashboard still identify the sign-in method and address during a replacement. Either outcome leaves OIDC in use. Only the first generation could roll back to an installation without OIDC, so installation details are temporarily unavailable in that case. A tool that presents a valid confirmation during recovery gets `503`. If the confirmation survives the change, the tool can retry with it. A wrong verifier or grant still fails the usual checks.

The existing `ReadBack` mechanism owns one task for the connection, with one pending request and a 200 ms pause between unsuccessful attempts. It reads only after a loss, within the platform database pool's limits. Every connection change already locks the permanent administrators' generation row. The reader takes that row `FOR SHARE NOWAIT` before reading settings in a fresh statement, which also covers a first connection with no settings row yet. The reader takes only locks and can release them without waiting for replication. Only the same outstanding loss accepts its result. A new loss has its own identity, even when a rolled-back write left the same generation available. A late answer from an earlier generation cannot replace a newer one.

A callback or renewal keeps the connection that supplied the provider and directory. A renewal pins the settings before looking up the token and reads the settings generation in the same query. It cannot send a token read from a different generation. After any address bindings, the transaction checks and locks the pinned connection before writing the session, tool sign-in or credential. The lock order lets a replacement take the generation row, the connection and then the session rows. A stale callback or a renewal whose session ended rolls back its bindings. A replacement deletes tool sign-ins before credentials so an exchange that wins the race leaves its credential visible to the deletion.

One binding owns the transaction through commit. Its cancellation invalidates only the entries it could have changed. A renewal can outlive the request waiting for it, so it first makes the affected Group membership and administrators' list unknown. It samples the administrator loss count after that step. Confirmation can then publish the list unless a further loss intervened. Directory Group names saved after commit must still match the pinned generation. Ordinary requests that need no renewal incur no new database work.
