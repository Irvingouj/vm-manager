import { defineManifest } from "@vm/sdk";

// Keep this a plain literal. The platform reads it without running it.
export default defineManifest({
  name: "{{name}}",
  description: "Greet the signed-in User and check that browser scripts load.",
  resources: {},
  static: { directory: "public" },
});
