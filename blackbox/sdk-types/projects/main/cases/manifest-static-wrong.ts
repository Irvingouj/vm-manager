// A `static` of another shape is a compile error (CONTRACT.md, "Static
// files: The Manifest"); the codes are the compiler's to choose, the
// words name what is wrong.
import { defineManifest } from "@vm/sdk";

export const wordNotKnown = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS2322 "single-page-application"
  static: { directory: "public", notFound: "index" },
});

export const noDirectory = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS2741 directory
  static: { notFound: "handler" },
});

export const directoryNotText = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS2322 number
  static: { directory: 5 },
});

export const memberUnknown = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS2322 headers
  static: { directory: "public", headers: {} },
});

export const notAnObject = defineManifest({
  name: "site",
  description: "A site.",
  resources: {},
  // @expect TS2322 string
  static: "public",
});
