First install dependencies in the project. A fresh plain starter has an
`outsider` User. Try `vibe request / --as outsider` for the greeting.
For an authorization test you need a handler that reads a shared Resource.
Sign in and pull it with a read Grant. For example, if the Resource is
`devops` and the route is `/api/reports`:

```sh
vibe pull devops
vibe request /api/reports --as builder
vibe request /api/reports --as outsider
vibe local operation-log
vibe local change-history
```

Expect the allowed User to see the test rows and the denied User to see
no rows and a clear refusal (403 if uncaught). Check the Operation log
for the refusal reason and confirm no unintended changes were made.

The Resources there are stand-ins with the real structure and none of the company's rows: a list is empty unless you give it test rows, and a refusal is real. The Grants of `vibe.dev.json` decide who may do what; `vibe pull` copies the Builder's own Grant there, for the test User `builder`. Add test Users and Grants of your own there for the other Groups the Application serves. The rules are the same on this machine as after deploying.

Test rows are SQL files of the project, never deployed: `test-rows/<name>.sql` for the stand-in of a pulled Resource `<name>`, and `test-rows/own-database.sql` for the own database, mostly `INSERT` statements. Each is loaded when it changes (a stand-in emptied first; the own database made anew first). Run `vibe local reset` to start the local databases over.

The local databases are not kept through a crash of the machine or a loss of power: they do not wait on the disk, so that local runs stay fast. A kill of `vibe` or of its Postgres loses nothing that was answered. After such a crash a local run may end `postgres-failed`; run `vibe local reset`, which starts the local databases anew and loads the test rows again. Rows that must be there after that belong in the project's `test-rows/` files, not only in the local databases.

For the Builder, run `vibe dev` (where it can keep running, never as a step that must finish): it serves the project at `http://<name>.localhost:7480/` in their browser, where they choose the test User, and rebuilds it when the project changes. While it runs, your own `vibe request` and `vibe local` commands are answered by that `vibe dev`, as fast as a page.
