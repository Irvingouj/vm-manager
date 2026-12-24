Before scheduling work, add `jobs: ["digest"]` to the literal Manifest
and a handler beside `fetch` in `defineApp`. This example only logs the
occurrence so it is safe to try more than once:

```ts
async job(event, ctx) {
  console.log("digest", event.id, ctx.user().id);
}
```

Check and deploy with approval (`vibe docs deployment`). Sign in as the User
who will own the Job. For an Application named `reports`, run:

```sh
vibe jobs run reports digest
vibe jobs list reports
```

To repeat hourly, get approval and run `vibe jobs schedule reports digest --every 3600`.
The first occurrence is after one interval. Use the id from the list in
`vibe jobs pause reports <id>` or `vibe jobs cancel reports <id>` to stop
future occurrences and retries. Cancellation is permanent.

A request handler can instead `await ctx.user().enqueue("digest", payload)`.
Validate the JSON payload (at most 16 KiB); never include credentials.
Each attempt runs as the initiating User with fresh access checks. Make
effects idempotent using `event.id` across retries, and await every effect
before returning.
