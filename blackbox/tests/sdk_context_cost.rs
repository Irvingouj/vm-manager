//! End-to-end GET latency, including the fresh context and the HTTP round trip.
//! Run explicitly with `--ignored --nocapture` inside scripts/test-scope.sh.

use std::time::Instant;

use blackbox::Vm;
use blackbox::people::ann;
use blackbox::sdk::{TSCONFIG, TempProject};

const RAW: &str = r#"globalThis.default = { fetch() { return new Response("ok"); } };"#;
const PAIRS: usize = 21;

fn sdk_bundle() -> String {
    let project = TempProject::new("context-cost");
    let result = project
        .write("tsconfig.json", TSCONFIG)
        .write("src/db/schema.ts", "export {};")
        .write(
            "manifest.ts",
            r#"import { defineManifest } from "@vm/sdk";
export default defineManifest({ name: "sdk-cost", description: "Context timing.", resources: {} });"#,
        )
        .write(
            "src/index.ts",
            r#"import { defineApp } from "@vm/sdk";
import manifest from "../manifest.ts";
export default defineApp(manifest, { fetch() { return new Response("ok"); } });"#,
        )
        .bundle();
    assert_eq!(result.code, Some(0), "{}", result.describe());
    result.stdout
}

fn get_ms(vm: &Vm, app: &str) -> f64 {
    let request = vm.request(app, "/").as_user(&ann());
    let start = Instant::now();
    let response = request.send();
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(response.body(), b"ok");
    ms
}

fn report(label: &str, mut samples: [f64; PAIRS]) {
    samples.sort_by(f64::total_cmp);
    let median = samples[PAIRS / 2];
    let p95 = samples[(95 * PAIRS).div_ceil(100) - 1];
    println!("{label}: median {median:.3} ms, p95 {p95:.3} ms");
}

#[test]
#[ignore = "manual timing probe; no latency threshold"]
fn fresh_context_with_and_without_the_sdk() {
    let sdk = sdk_bundle();
    println!("Bundle bytes: raw {}, SDK {}", RAW.len(), sdk.len());
    let vm = Vm::with_stand_in(&[]);
    vm.install("raw-cost", RAW);
    vm.install("sdk-cost", &sdk);

    let mut raw = [0.0; PAIRS];
    let mut bundled = [0.0; PAIRS];
    let mut delta = [0.0; PAIRS];
    const WARMUP: usize = 3;
    for pair in 0..WARMUP + PAIRS {
        let (raw_ms, sdk_ms) = if pair % 2 == 0 {
            (get_ms(&vm, "raw-cost"), get_ms(&vm, "sdk-cost"))
        } else {
            let sdk_ms = get_ms(&vm, "sdk-cost");
            (get_ms(&vm, "raw-cost"), sdk_ms)
        };
        if let Some(i) = pair.checked_sub(WARMUP) {
            raw[i] = raw_ms;
            bundled[i] = sdk_ms;
            delta[i] = sdk_ms - raw_ms;
        }
    }
    report("Raw", raw);
    report("SDK", bundled);
    report("Paired SDK minus raw", delta);
}
