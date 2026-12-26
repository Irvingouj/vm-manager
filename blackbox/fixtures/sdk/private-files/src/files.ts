import { PlatformError, type FileInfo, type Storage } from "@vm/sdk";

function metadata(file: FileInfo) {
  const { key, size, contentType, lastModified, httpEtag } = file;
  return { key, size, contentType, lastModified, httpEtag };
}

interface Handles {
  id: string;
  application(): Storage;
  userOwnStorage(): boolean;
  shared?(): Storage;
}

export async function handle(request: Request, handles: Handles): Promise<Response> {
  const url = new URL(request.url);
  const [, scope, action] = url.pathname.split("/");
  const key = url.searchParams.get("key") ?? "docs/file";
  if (action === "ping") return new Response(handles.id);

  try {
    if (action === "user-storage") {
      return Response.json({ present: handles.userOwnStorage() });
    }
    if (action === "snapshot") {
      const app = await handles.application().get(key);
      return Response.json({ application: app ? await app.text() : null });
    }
    const files = scope === "shared" ? handles.shared?.()
      : scope === "application" ? handles.application() : undefined;
    if (!files) return new Response(null, { status: 404 });
    switch (action) {
      case "put":
        return Response.json(
          metadata(await files.put(key, request.body, { contentType: "application/x-private" })),
        );
      case "broken": {
        let first = true;
        const body = new ReadableStream<Uint8Array>({
          pull(controller) {
            if (first) controller.enqueue(new Uint8Array([1, 2, 3]));
            else controller.error(new Error("upload interrupted"));
            first = false;
          },
        });
        return Response.json(await files.put(key, body));
      }
      case "head": {
        const info = await files.head(key);
        return Response.json({
          info: info && metadata(info),
          date: info?.lastModified instanceof Date,
        });
      }
      case "get": {
        const file = await files.get(key, { range: { offset: 2, length: 4 } });
        if (!file) return Response.json(null);
        return Response.json({ range: file.range, size: file.size, text: await file.text() });
      }
      case "serve":
        return await files.serve(request, key);
      case "list": {
        const cursor = url.searchParams.get("cursor");
        const limit = Number(url.searchParams.get("limit") ?? 100);
        const page = await files.list(cursor === null ? { limit } : { cursor, limit });
        return Response.json({
          keys: page.files.map((file) => file.key),
          folders: page.folders,
          cursor: page.cursor,
        });
      }
      case "delete":
        await files.delete(key);
        return new Response(null, { status: 204 });
      default:
        return new Response(null, { status: 400 });
    }
  } catch (error) {
    if (!(error instanceof PlatformError)) throw error;
    return Response.json({ code: error.code, refused: error.refused, detail: error.detail });
  }
}
