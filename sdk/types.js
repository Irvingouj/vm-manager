// @vm/sdk's public types: what an Application is written with (blackbox/CONTRACT.md, "The SDK").
//
//   manifest.ts:   export default defineManifest({ name, description, resources })
//   src/index.ts:  export default defineApp(manifest, { fetch(request, ctx) { ... } })
//
//   ctx.user().db("devops")   a shared database declared in manifest.ts, as the User
//   ctx.user().ownDb()        the Application's own database, as the User
//   ctx.app().ownDb()         the Application's own database, as the Application
//   ctx.user().storage("marketing")  a Storage Resource declared in manifest.ts, as the User
//
// A handle is a Drizzle database typed with that database's structure: a
// shared one from resources/<name>/ (linked by its generated index.ts), the
// own one from src/db/schema.ts (tsconfig "paths": "@vm/own-structure").
// The types guide; the platform decides. Every operation is decided by the
// host from the request in flight, and the database role is the boundary.
export {};
