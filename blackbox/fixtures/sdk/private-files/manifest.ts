import { defineManifest } from "@vm/sdk";

export default defineManifest({
  name: "private-files",
  description: "Private uploads alongside shared files.",
  resources: {
    marketing: { kind: "storage", access: "write" },
  },
});
