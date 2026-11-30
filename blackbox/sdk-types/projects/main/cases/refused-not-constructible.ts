// Application code cannot make a PlatformError: the constructor is private
// (CONTRACT.md, "The types"; at run time it throws a TypeError, which
// blackbox/tests/sdk_refusals.rs checks).
import { PlatformError } from "@vm/sdk";

// @expect TS2673 Constructor of class 'PlatformError<C>' is private
export const bare = new PlatformError();
// @expect TS2673 Constructor of class 'PlatformError<C>' is private
export const withArguments = new PlatformError(Symbol(), "no-grant", {}, { message: "", refused: true });
