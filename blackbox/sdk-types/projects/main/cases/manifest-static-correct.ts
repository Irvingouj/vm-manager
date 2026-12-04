// `static` is an optional member of the Manifest (CONTRACT.md, "Static
// files: The Manifest"): `directory`, and `notFound` of two words.
import { defineManifest } from "@vm/sdk";

export const handlerOnMiss = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  static: { directory: "public" },
});

export const singlePage = defineManifest({
  name: "site",
  description: "A single-page site.",
  resources: { devops: { kind: "postgres", access: "read" } },
  static: { directory: "web/dist", notFound: "single-page-application" },
});

export const explicitHandler = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  static: { directory: "public", notFound: "handler" },
});

export const noStatic = defineManifest({
  name: "site",
  description: "No static files.",
  resources: {},
});
