// The site's base path: the one reader of `BASE_PATH`, shared by the build
// (build.mjs), the link check (scripts/check-links.mjs) and the preview
// (scripts/preview.mjs), so that the three agree on the variable's name, its
// default and its form.

/** `text`, or `BASE_PATH`, or `/`, with a `/` at each end. */
export function basePath(text = process.env.BASE_PATH) {
  let base = text || "/";
  if (!base.startsWith("/")) base = "/" + base;
  if (!base.endsWith("/")) base += "/";
  return base;
}
