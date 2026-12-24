import { defineManifest } from "@vm/sdk";

// The reference Application of the eight-step demonstration: what it is for
// and the one shared database it reads.
export default defineManifest({
  name: "incident-board",
  description: "Tracks open incidents and the notes the team writes on them.",
  resources: {
    devops: { kind: "postgres", access: "read" },
  },
});
