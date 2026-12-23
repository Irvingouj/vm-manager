---
status: accepted
---

# A Grant is given to a person, a Group or everyone, and a Group is the platform's own, with a source

ADR 0003 bound access to the company's directory and to nothing else: a Grant named a Group, never a person; a Group was whatever the identity provider reported at sign-in; the platform defined none of its own; and the Platform administrators were the members of one such Group. That holds only for a company whose identity provider puts Group names in the ID token, and no provider does so without being configured to (`docs/research/enterprise-access-without-idp-groups.md`):

- Google Workspace never puts Groups in an OIDC ID token.
- Microsoft Entra ID sends object ids, not names, and above 200 Groups sends none, with a pointer in their place.
- Okta, Keycloak, Auth0 and the others need a claim configured by the company's own administrators, each under another name and in another shape.

On a real installation (2026-11-20, Entra ID, reported by the product owner) the first person to sign in was "in no Group" and could use nothing a Platform administrator does until an app role had been made for them in Entra. And the program reads a Groups claim that is absent, or of another shape, as "no Groups", without a word (`crates/vibe/src/oidc/token.rs`, read 2026-11-29).

The product owner decided the following on 2026-11-29, in a session that went through the kinds of company one at a time: a team of 5 to 30 with no directory groups; a Google Workspace company; a mid-size company on Okta or Entra where a change at the identity provider is a ticket to IT; a large enterprise where directory groups are the one source of truth. Nothing of it is built yet. Status `accepted`: the six decisions below are the product owner's; what is marked "chosen by the agent" is technical and stands until somebody finds a reason against it.

## What is decided

**1. The platform is usable in full by every kind of company.** A company whose identity provider reports no Group loses no function: it registers Resources, says who may reach them, and has every operation in the Operation log, like any other.

**2. A Grant is given to a person, to a Group, or to everyone.** A Group is the platform's own object, and has a **source**:

- a Group **from the directory**: its members are whatever the company's directory says, the platform cannot change them, and it learns them from the identity provider (decision 6);
- a Group **of the platform**: made in the platform, its members kept there by hand.

Both are Groups wherever a Group is used: a Grant, the sharing of an Application, its Contributors, the administrators' list. A person is named as sharing already names one (a User, or an email before their first sign-in).

**3. The Platform administrators are a list of people and Groups**, the same "who" as a Grant's. The first is named when OIDC is connected, by whoever connects it. Someone with a shell on the installation's host can add an administrator with a command there, whatever the identity provider says: that is the way back when the list no longer holds anyone who can sign in. (Who has that shell can already read the installation's key and the platform database.)

**4. Only Platform administrators write Grants and keep the platform's Groups.** The Resource owner stays a recorded contact: a person who wants access asks them, or asks IT directly, and IT writes the Grant. Whether an owner writes the Grants of their own Resource is not decided here and not ruled out.

**5. Everyone signed in can be given a Grant, at any Access level.** At `structure` and `read` it is an ordinary Grant. **At `write` it is a dangerous operation and needs a person's confirmation**: typed at the terminal where the command runs, or typed on a page of the Dashboard. A script or a Coding agent cannot make it silently.

**6. Where the directory can be asked, it is asked.** Each kind of identity provider has its own way to a person's Groups: the ID token's claim where the provider puts them there, a question to the directory where it does not or cannot (Entra past its limit, Google always). Where no way exists or none is set up, the company uses Groups of the platform and Grants to people, and lacks nothing.

## Chosen by the agent

- **Missing Group information is said, never guessed.** When the token carries a pointer in place of its Groups (Entra's `_claim_names`, `hasgroups`), a claim of a shape the program cannot read, or no claim where one is expected, the sign-in is not read as "no Groups" in silence: the person and the Platform administrators are told what was missing, and the program's log has it. What exactly is refused and what is shown is the ticket's.
- **A person named by email is bound at their first sign-in** to the identity provider's stable identifier (`sub`), and the email is not what decides afterwards. The research found every provider saying the same; Microsoft says not to authorize by `email` at all.
- **Entra is asked with the signed-in person's own token** (Microsoft Graph, the person's transitive memberships), so the platform holds no key that reads the company's whole directory; read in Microsoft's documentation, not run. **Google can only be asked with a key the company gives** (a service account); it is optional, and without it a Google company works with Groups of the platform. Every other provider is read from the token, from one claim or several.
- **A Group from the directory is known by the directory's stable id** where it has one (Entra's object id) and shown with a name; a Group of the platform and a Group from the directory of the same name are two Groups.
- **The confirmation of decision 5**: at a terminal the command asks for the Resource's name to be typed; without a terminal it does nothing and ends as a command whose next step is a person's, naming the Dashboard's page, where a signed-in Platform administrator types the same.
- **The order of the work** (left to the agent by the product owner): after "Each Application's code runs in a process of its own", four tickets in a row: the administrators' list and missing Group information said; Grants to a person and to everyone; Groups of the platform; the ways to ask each directory, Entra before Google.

## What this changes in earlier decisions

- **ADR 0003**, "Who holds what": "A Grant names a Group, never a single User", "the platform defines none of its own" and "Platform administrators are the members of one directory Group ... The platform keeps no administrator accounts of its own" are replaced by decisions 2 and 3. What stays: access is governed on the User; a Grant covers the whole Resource and holds in every Application; an Application reaches only what it declares; only Platform administrators write Grants in this milestone. The platform still keeps no passwords and no accounts: an administrator is a person the identity provider signs in.
- **ADR 0023**: "a Grant to one User" was not taken there and is taken here; "A Group is a name the administrator writes" and "the directory is reached only at sign-in" hold for Groups from the directory until the fourth ticket, and no longer describe every Group.
- **ADR 0018**: one Groups claim named at the connection becomes one of the ways of decision 6.
- **`CONTEXT.md`**: Grant, Group and Platform administrator are rewritten in the same commit as this ADR. `blackbox/CONTRACT.md` changes ticket by ticket.

## What was considered and not taken

- **Grants to people and to directory Groups only, no Groups of the platform** (the agent's first recommendation: a second place where membership lives goes stale when someone changes teams). Dropped after the research: nearly every product surveyed grants to a group object of its own that the directory is one feeder of, and keeps the two apart by making the directory's groups read-only inside the product.
- **Usable in part for companies without Groups** (their own databases and sharing, no shared Resources). Not taken: reaching shared, IT-governed Resources is what the platform is for.
- **The first person to sign in is the administrator.** Who clicks first should not decide who runs the platform.
- **The Resource owner writes the Grants of their Resource** (the agent's recommendation). Not now: one place to ask, IT, is simpler, and people can reach IT.
- **Everyone only up to `read`** (the agent's recommendation). The product owner wants `write` possible and hard to do by accident.
- **No question to the directory in this milestone** (the agent's recommendation). The product owner: where it can be looked up, look it up.
- **A switch that forbids Grants to people.** Not needed while only Platform administrators write Grants: IT decides by what it writes.
- **SCIM** (the directory pushing Groups to the platform). What large products do; it is a server the platform would have to be, and a ticket of its own later.

## What this does not close

- **How fresh a directory Group's members are.** Today a User's Groups are those of their last sign-in or renewal; a question to the directory has its own delay (the research has Google taking up to 24 hours to show a change through one of its APIs). The fourth ticket says what is promised.
- **The key a Google company gives**: where it is kept (sealed, as ADR 0021 keeps a login), how it is replaced, and what it may read.
- **Nested groups** are counted differently by each way of asking (Entra's token and Graph include them; "groups assigned to the application" does not).
- **"Who can reach this Resource" and "what can this person reach"** now have three kinds of answer (a person, a Group, everyone); the listings of ADR 0023 are extended in the second and third tickets.
- **An email the identity provider does not vouch for** (guests of another tenant, federated accounts): whether such a person can be named before their first sign-in is the second ticket's.

## How we know

- The six decisions: the product owner's words in the session of 2026-11-29, summarised back to them and confirmed before this was written.
- What other products do, and what each identity provider offers: `docs/research/enterprise-access-without-idp-groups.md`, with a source and a mark on each claim. Its pages were read by research agents through a tool that returns a summary of a page; the driving session read the report, not the pages.
- That an absent or misshapen claim is read as no Groups, and that Groups are renewed with the session: read in `crates/vibe/src/oidc/token.rs` and `crates/vibe/src/oidc/sessions.rs` by the driving session, not run for this.
- The installation on Entra ID of 2026-11-20: as the product owner reported it; not reproduced.
- Nothing here is built or tested yet.

## Resource discovery, Grant commands and pulls, 2026-12-13

Chosen by the agent for [Separate Resource discovery, Grant decisions and pulls from HTTP](https://github.com/Irvingouj/vm-manager/issues/167).

Both gates keep the result of the existing Platform administrator check. A successful check produces a private `administrators::Approval` carrying a copy of the User id. The copy lets the gate retain the User for presentation and keeps the audit actor with the approval. Other Users need no copy. The API moves the proof out of the request when extracting its administrator. Neither surface needs another check after reading a form.

A Grant setting first binds a level valid for the Resource's kind to that Resource. Confirmation consumes the holder and checks the name for write access to everyone. The resulting `Confirmed` holds the Resource, level and holder together. A setting consumes that single command. A revocation carries its own Resource and holder. Both writes borrow the gate's approval. A local stand-in can receive a Grant only for a Group through the separate local path.

The API and Dashboard share the discovery and Grant readings in `resource_access`. A list has one read-back deadline of one second. A Resource with no Grant remains discoverable. If the program cannot establish a Grant, the API refuses the reading and the Dashboard marks the affected declaration unknown. The two administrator lists use the same byte-limited presentation and stop asking for Resources when the page is full.

A signed-in User pulls a registered Resource outside Application code. The request is in flight and both the declared and required level are Structure. Under these fixed inputs the remaining test in `authz::decide` is whether `authz::held` reaches Structure. The pull now calls `held` once. That same result supplies the level and the winning holder in the Operation log, preserving tie order. A refusal gets its own entry before any attempt to take a database place.

A database pull tries one of two places on its Resource, then starts the Operation log entry. Busy work finishes that entry without a duration or database work. Only a pull holding a place and a started entry can read the shared database. Disconnecting cancels the read. The owner finishes the log entry even after the caller leaves. The Resource and installation places return only when both settlement and any running definition worker have ended (ADR 0045). The database timer ends before encoding. The byte bound on the encoded response still determines the final outcome. Storage pulls time the metadata answer and need neither a database place nor a file operation.
