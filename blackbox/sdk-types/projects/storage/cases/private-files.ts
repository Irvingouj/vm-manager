import { defineApp, type Storage } from "@vm/sdk";
import manifest from "../manifest.ts";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    const app: Storage = ctx.app().ownStorage();
    await app.put("copy", request.body);
    await app.delete("copy");
    // @expect TS2551 Property 'ownStorage' does not exist on type
    ctx.user().ownStorage();
    // @expect TS2551 Property 'ownStorage' does not exist on type
    ctx.user().ownStorage("another-user");
    // @expect TS2349 This expression is not callable
    ctx.user()();
    const plain = () => 1;
    // @expect TS2339 Property 'storage' does not exist on type '() => number'
    plain.storage("x");
    // @expect TS2554 Expected 0 arguments
    ctx.app().ownStorage("marketing");
    return app.serve(request, "copy");
  },
});
