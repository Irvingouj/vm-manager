// The `no-grant` refusal says which Grant decides (CONTRACT.md, "A Grant is
// given to a person, a Group or everyone: Who is allowed"): `through` is
// `{ user }`, `{ group }`, `{ everyone: true }` or null, read-only, and
// nothing else. A Group's has `source` beside it (CONTRACT.md, "Groups of
// the platform: What changes in earlier sections": `readonly source:
// "directory" | "platform"`).
import { PlatformError } from "@vm/sdk";

type Through =
  | { readonly user: string }
  | { readonly group: string; readonly source: "directory" | "platform" }
  | { readonly everyone: true }
  | null;

export function throughOf(error: PlatformError): Through | undefined {
  if (PlatformError.is(error, "no-grant")) {
    const through: Through = error.detail.through;
    return through;
  }
  return undefined;
}

export function whoDecides(error: PlatformError): string {
  if (PlatformError.is(error, "no-grant")) {
    const through = error.detail.through;
    if (through === null) return "nothing reaches the User";
    if ("user" in through) return `their own Grant (${through.user})`;
    if ("group" in through) return `the Group ${through.group} (${through.source})`;
    const everyone: true = through.everyone;
    return everyone ? "everyone's Grant" : "";
  }
  return "";
}

export function notAString(error: PlatformError): string | undefined {
  if (PlatformError.is(error, "no-grant")) {
    // @expect TS2322 is not assignable to type 'string'
    const through: string = error.detail.through;
    return through;
  }
  return undefined;
}

export function readOnly(error: PlatformError): void {
  if (PlatformError.is(error, "no-grant")) {
    const through = error.detail.through;
    if (through !== null && "group" in through) {
      // @expect TS2540 Cannot assign to 'group' because it is a read-only property
      through.group = "admins";
    }
  }
}

export function sourceIsOneOfTwo(error: PlatformError): void {
  if (PlatformError.is(error, "no-grant")) {
    const through = error.detail.through;
    if (through !== null && "group" in through) {
      // @expect TS2367 This comparison appears to be unintentional
      if (through.source === "other") return;
    }
  }
}

export function sourceIsReadOnly(error: PlatformError): void {
  if (PlatformError.is(error, "no-grant")) {
    const through = error.detail.through;
    if (through !== null && "group" in through) {
      // @expect TS2540 Cannot assign to 'source' because it is a read-only property
      through.source = "platform";
    }
  }
}
