import { defineManifest } from "@vm/sdk";

export default defineManifest({
  name: "transcriber",
  description: "Calls one service with one of two Application Secrets.",
  resources: {},
  jobs: ["transcribe"],
  secrets: ["speech", "backup"],
});
