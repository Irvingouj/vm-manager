import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

async function waitForDeploy(target: string) {
  const ready = await fetch(new URL("/hold", target).href);
  await ready.text();
}

export default defineApp(manifest, {
  async job(event, ctx) {
    const target = String(event.payload);
    if (event.attempt === 1) await waitForDeploy(target);
    const response = await ctx.user().secret("speech").fetch(target);
    await response.text();
  },

  async fetch(request, ctx) {
    const url = new URL(request.url);
    const target = url.searchParams.get("target") ?? "";
    const user = ctx.user();
    if (url.pathname === "/malformed") {
      try {
        // @ts-expect-error A damaged stored name does not make this a valid Secret.
        await user.secret("Speech").fetch(target);
        return Response.json({ accepted: true });
      } catch (error) {
        return Response.json({ refused: String(error) }, { status: 400 });
      }
    }
    const service = user.secret(url.pathname === "/backup" ? "backup" : "speech");

    // Checked by the project's type check during `vibe deploy`. These must
    // fail to type-check even though the handler never takes this branch.
    if (url.pathname === "/type-check") {
      // @ts-expect-error The Manifest did not declare this name.
      user.secret("not_declared");
      // @ts-expect-error A handle does not expose a value.
      void service.value;
    }

    let response: Response;
    switch (url.pathname) {
      case "/during-deploy":
        await waitForDeploy(target);
        response = await service.fetch(target);
        break;
      case "/alternate":
        await (await service.fetch(target)).text();
        await (await fetch(target)).text();
        await (await user.secret("backup").fetch(target)).text();
        response = await fetch(target);
        break;
      case "/forward":
        response = await fetch(target, { headers: request.headers });
        break;
      case "/upload":
        response = await service.fetch(target, {
          method: "POST",
          headers: { "x-purpose": "transcription-marker" },
          body: request.body,
        });
        break;
      case "/conflict":
        response = await service.fetch(target, {
          headers: { [url.searchParams.get("header") ?? "Authorization"]: "from-code" },
        });
        break;
      case "/follow":
        response = await service.fetch(target, { redirect: "follow" });
        break;
      default:
        response = await service.fetch(target);
    }
    return Response.json({
      status: response.status,
      text: await response.text(),
      redirected: response.redirected,
      location: response.headers.get("location"),
      handle: service,
    });
  },
});
