---
status: accepted
---

# The modules of the program depend one way, and a test holds them to it

Written on 2026-11-29 in the work of the branch `entropy/reduction`. Every choice here is technical and chosen by the agent; nothing an outsider can observe changes.

## Why

The package `vibe` is one crate of some forty modules. Read from the code on 2026-11-29 (paths beginning `crate::<module>` outside comments and test modules), twenty of them formed one cycle: each could reach each other. The causes were small and many: a helper that lived in the first module that needed it and was then imported from there (`registry::hex`, `registry::statement_timeout`, `sent::OwnedTask`), the installation's key living under `oidc` though Resources and own databases are sealed with it, the platform's own names under the domain defined in three modules, a constant derived across layers. None was a decision; each made the next one easier.

A cycle that size means no module can be read, changed or given to an agent without the others, and nothing says where a new thing belongs.

## What is decided

**One order.** `docs/architecture/module-map.md` lists the modules of the package, and a module depends only on modules listed before it. The file is the one statement of the order; it also says what each module is, which state it owns and where the things many modules need have their one home.

**Held by a test.** `blackbox/tests/structure_modules.rs` reads that file and the source and fails on a dependence that points at a later module, on a module the list does not have, and on a listed module that is gone. It needs no build of the program and runs in under a second.

**Exceptions are named and only shrink.** A cycle that cannot be taken apart now is a line of the file with its reason. A second test fails when such a line is no longer needed, so it is taken out. There is one: `app_logs`, `gateway`, `runner`, left because the runner is being split by ADR 0024.

**How a refused dependence is answered** (the file says the same): the thing depended on moves to a module both may reach, or to a small module of its own when it belongs to neither (`hex`, `task`, `answer`); only when the order itself was wrong is the list changed.

## What was considered

- **Several crates**, so that the compiler refuses a cycle. The strongest form, and the dearest: every boundary becomes a public interface, and build times and the tool's single binary are touched. Left for when a boundary has proved itself; the list is how one would be cut.
- **Numbered layers**, a module depending only on lower layers. It forbids more than cycles (a new dependence between two modules of one layer), which is noise: the order allows whatever does not point backwards.
- **Only "no cycle"**, with no declared order. It does not say which of two modules is the lower one, so the first dependence written decides it by accident, which is how the cycle grew.

## What it does not do

It is about the top-level modules of one package. It says nothing of what happens inside a module, of the `blackbox` crate (which depends on no product crate, a rule of its own), or of the SDK.

## Addendum of 2026-12-13

The engine split in ADR 0024 left two groups with cycles. A group exception allowed a new dependency inside the group to go unnoticed. For example, Logs could begin depending on the Gateway while both still used the Request runner.

Chosen by the agent for [Record the Rust design, measure execution and pin existing dependency exceptions](https://github.com/Irvingouj/vm-manager/issues/142). The [module map](../architecture/module-map.md) now lists each exceptional direction with its reason. In each product crate, `structure_modules` compares the sorted list of observed dependencies against the order with the sorted list of exceptions. Each dependency must occur exactly once in the list. A reversed, unknown or obsolete entry fails too. The definition of a dependency stays the same. See the [starting measurements](../architecture/functional-baseline.md) for the three directions still present at v0.1.8.

## The program has no exceptions, 2026-12-13

Chosen by the agent for [Remove the Logs, Gateway and Request runner cycle](https://github.com/Irvingouj/vm-manager/issues/154). The Request runner depends on Logs for observations and on the Gateway for request resources. Both modules work independently of the runner (ADR 0045). With the last exception removed from `vibe`, `structure_modules` rejects even a documented dependency against its order. The protocol and engine still have their own lists.

## All three crates follow their module order, 2026-12-13

Chosen by the agent for [Own engine invocation, cancellation and recovery](https://github.com/Irvingouj/vm-manager/issues/160). The engine's native callbacks and host share the private `call_bounds` module. It owns the counts and the reservation that follows a call until its answer. Only the native adapter translates a reservation decision into the vendored callback's return type. With the last dependency against the order gone, `structure_modules` requires all three exception lists to remain empty.
