---
status: proposed
---

# An Application uses a credential only through a call to its bound service

“Application Secrets: use a named credential on an approved outbound call” (#137) brings a part of Milestone 2 forward. The vision gives credential management to IT. A Builder needs a way to call a service that requires an API key without putting the key in source, a bundle, a local project, or a request from a User.

## Decision

The following choices are the agent's. Who may set and remove Secrets is open in #140; the default is Platform administrators. A Contributor can see the list of bindings for their Application. Neither can retrieve a stored value.

- Bind a Secret to one Application and a fixed HTTPS host and port, with a fixed authentication scheme. Reuse the canonical outbound destination rules (ADR 0020). The installation's outbound list remains a separate requirement: a registration cannot open a host.
- Make the name part of the Version's Declared access. The platform checks that Version and the Trusted context at call time. The User remains the actor in the Operation log. A Secret gives no Grant to a shared Resource.
- Keep credentials outside Versions. Use ADR 0021's installation key and sealing mechanism with a distinct purpose, authenticating the Application identity, name, destination and scheme. Bind unambiguous fields, not concatenated variable-length text. Read the current binding for each credentialed operation. Rotation, deletion and a return to an earlier Version must never restore a superseded value.
- Only the host adds the header. A credentialed request has no automatic second hop. Limit the first schemes to Bearer and X-Api-Key; do not put credentials in URLs. Refuse unavailable bindings rather than making a request with different credentials.

## Consequences

The configured service receives the credential and can disclose it, including in its response. The administrator must trust the entire destination, not just one path. A Contributor can deploy code that uses every operation the credential authorizes on that service. Choose a narrow service credential; for authority limited to a business operation, use a separately governed Integration. This arrangement does not give an Application the ability to sign arbitrary bodies or use a credential offline.

Returning a string to Application code would make it trivial to write the value to a log or return it to any User. Automatically attaching a header to ordinary `fetch` would grant the credential to requests that never asked to use it, including a proxy forwarding a User's request. Both alternatives are rejected.

## Sending one request to the checked destination

Chosen by the agent for [Bind Secret use to the approved outbound destination](https://github.com/Irvingouj/vm-manager/issues/157).

The trust boundary is platform assembly and the registry's selection of a serving Version. Each registry keeps a private issuer. Assembly gives the corresponding verifier to the sender alongside the installation's database, vault and outbound policy. The issuer and verifier share one allocation for the registry's lifetime. Creating another pair cannot produce evidence accepted by that sender.

The registry pairs its issuer with a Version from the same lookup that supplies its lists and stop signal. The request retains the selected Application, Version and declaration as one immutable subject. For a Version declaring Secrets this costs one extra shared reference per installed request. A local run and a bundle load have no evidence. The sender compares the allocation identities and checks the name in that snapshot. This preserves the declaration of an in-flight request across a deployment without reading the Version again.

The Gateway checks the list and platform address before taking a body. Each allowed hop owns an immutable destination. Sending consumes the hop and performs the credential checks, including a fresh read of the exact binding, before any DNS lookup or connection. Only the credentials module can derive the Application Secret key or open the sealed value. The salt, authenticated fields and stored bytes are unchanged.

The wire implementation resolves the name, checks every address, connects to a checked address, verifies TLS and builds the request from the same target. It adds a sensitive header just before sending. The connection returned with the response can only be driven to completion. The Gateway keeps cancellation, time limits, accounting and the Operation log around the complete operation. A plain redirect needs a fresh destination check. A Secret call ends with the first response.
