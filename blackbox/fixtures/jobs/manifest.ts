import { defineManifest } from "@vm/sdk";

export default defineManifest({
  name: "dispatch",
  description: "Records each attempt as the User who asked for it.",
  resources: {},
  jobs: ["digest", "transcribe", "retry", "fail", "slow", "recurse"],
});
