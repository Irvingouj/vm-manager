---
status: accepted
---

# A request's limits are the installation's, set through the API while it runs

Chosen by the agent for the ticket "Limits per request". What it decides for the people who use the product is the default of the issue "Limits per request: who sets them, and what a User sees"; the product owner's answer there changes this record.

## Why

Every limit on a request was a constant of the program (30 seconds, 2 seconds of CPU, 64 MiB, 8 MiB of a response, 10 seconds, 10,000 rows and 8 MiB for a statement). The ticket asks that a Platform administrator can change them. A Platform administrator is a role in the product, not a person with access to the host: what they change, they change through the platform's API, as they change the outbound list and the administrators' list.

## Decision

- **One set of limits for the installation.** Not one for each Application: the spec's Milestone 1 has one list of everything platform-wide (the outbound hosts, the administrators), and nothing yet says which Application deserves more. The limits travel with each request to the engine process (`EngineLimits` in the request's head), so a set for one Application can be added later without changing how a limit is applied.
- **Kept in the platform database, held by the program in memory, written through `/v1/limits`**, like the outbound list: a request and a statement read no database for their limits. A setting read at start (rule 27, the environment) was the cheaper mechanism and was not taken: it needs access to the host and a restart.
- **A closed set of names**, one `words!` enum (rule 28): `request-time`, `request-cpu`, `request-memory`, `request-operations`, `response-size`, `statement-time`, `statement-rows`, `statement-size`. Each has a unit, a default, a least and a most that are the program's, not the installation's. The numbers are in `blackbox/CONTRACT.md`, "Limits per request: The limits".
- **A request takes its limits when its code is given it** and keeps them; a statement takes the statement limits when it begins. A change never cuts what is under way.
- **While a write's answer is lost, the limit is what it was before** (never a third number), and the program reads the table back by itself. A limit is not a decision about who may see what: holding the earlier number for a few seconds harms nobody, and it needs no refusal of requests meanwhile.
- **A request ended at a limit says which** in a response header, `x-vm-limit`, with a closed set of words; the status stays `500` and the body stays words for a person.
- **A count of a request's calls in all** (`request-operations`), past which a call is refused `limit` `operations`; the request is not ended for it.

## What is not decided here

The bounds on what is under way at once (calls not yet answered, outbound calls, Storage bodies, the shares) stay fixed numbers. Whether they become limits of this set is a later question; the mechanism takes a new name without a change.
