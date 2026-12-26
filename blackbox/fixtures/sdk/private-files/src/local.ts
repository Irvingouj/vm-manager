import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";
import { handle } from "./files.ts";

// Installed as src/index.ts beside the local project's empty Manifest.
export default defineApp(manifest, {
  async fetch(request, ctx) {
    return handle(request, {
      id: ctx.user().id,
      application: () => ctx.app().ownStorage(),
      userOwnStorage: () => "ownStorage" in ctx.user(),
    });
  },
});
