// @vm/sdk: what Application code imports (blackbox/CONTRACT.md, "The SDK").
// The Trusted context itself is made by the runtime (runtime.ts), which the
// bundle's entry puts around the Application. The public types are in
// types.ts; they are exported from here.
import { APP_MARK } from "./values.js";
export { PlatformError } from "./errors.js";
/**
 * The Manifest. Its argument must be a plain literal: the platform reads it
 * from manifest.ts without running any code. At run time it is the value
 * itself. Write the argument as a plain literal: the platform reads
 * manifest.ts without running it.
 */
export function defineManifest(manifest) {
    return manifest;
}
/** The Application: its Manifest and its `fetch(request, ctx)`. */
export function defineApp(manifest, handlers) {
    const app = {
        manifest,
        ...(handlers.job === undefined ? {} : { job: handlers.job.bind(handlers) }),
        fetch(request, ctx) {
            return handlers.fetch(request, ctx);
        },
    };
    // The mark `serve` looks for: what is not marked registers no handler.
    Object.defineProperty(app, APP_MARK, { value: true });
    return Object.freeze(app);
}
