// A `static` of another shape is a compile error (CONTRACT.md, "Static
// files: The Manifest"); the codes are the compiler's to choose, the
// words name what is wrong.
import { defineManifest } from "@vm/sdk";

export const wordNotKnown = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS* "single-page-application"
  static: { directory: "public", notFound: "index" },
});

export const noDirectory = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS* directory
  static: { notFound: "handler" },
});

export const directoryNotText = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS* number
  static: { directory: 5 },
});

export const memberUnknown = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS* headers
  static: { directory: "public", headers: {} },
});

export const notAnObject = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS* string
  static: "public",
});
