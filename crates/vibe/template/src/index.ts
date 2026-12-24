import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";

/** `text` made safe to put in a page: HTML's special characters escaped. */
function escapeHtml(text: string): string {
  return text.replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);
}

export default defineApp(manifest, {
  async fetch(_request, ctx) {
    // Every request is signed in: ctx.user() is the person asking.
    const user = ctx.user();
    const page = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Hello</title>
  <style>
    :root { color-scheme: light dark; }
    body {
      margin: 0 auto;
      max-width: 30rem;
      padding: 4rem 1rem;
      font: 1rem/1.5rem system-ui, sans-serif;
      background: light-dark(#f6f3ec, #12110e);
      color: light-dark(#16140f, #ece7dc);
      overflow-wrap: anywhere;
    }
    p { margin: 0; }
    p:first-child { font-size: 1.5rem; line-height: 2rem; font-weight: 600; }
    p + p { margin-top: 0.75rem; color: light-dark(#57534e, #b5ad9c); }
  </style>
</head>
<body>
  <main>
    <p>Hello, ${escapeHtml(user.id)}.</p>
    <p>Edit <code>src/index.ts</code>.</p>
  </main>
</body>
</html>
`;
    return new Response(page, { headers: { "content-type": "text/html; charset=utf-8" } });
  },
});
