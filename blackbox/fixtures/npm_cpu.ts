import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

export default defineApp(manifest, {
  async fetch(request, ctx) {
    switch (new URL(request.url).pathname) {
      case "/busy": {
        const deadline = Date.now() + 600;
        // Bound the work even if the clock stalls and CPU enforcement fails.
        for (let i = 0; i < 30_000_000; i++) {
          if (Date.now() >= deadline) break;
        }
        return new Response("finished within budget");
      }
      case "/wait": {
        const start = Date.now();
        await new Promise<void>(resolve => setTimeout(resolve, 800));
        return new Response(Date.now() - start > 100 ? "waited" : "timer returned early");
      }
      case "/healthy":
        return new Response(`healthy ${ctx.user().id}`);
      default:
        return new Response("unknown path", { status: 404 });
    }
  },
});
