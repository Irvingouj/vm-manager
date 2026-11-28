use ring::digest;
use v8;

pub(super) fn setup_digest(scope: &mut v8::PinScope, subtle_obj: v8::Local<v8::Object>) {
    // Native digest function: __nativeDigest(algorithm, data) -> ArrayBuffer
    let digest_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut retval: v8::ReturnValue| {
            if args.length() < 2 {
                retval.set(v8::undefined(scope).into());
                return;
            }

            // A name: a string of at most 1 KiB; a view here is refused,
            // never turned into a string of its numbers.
            let algo = match crate::v8_helpers::name_arg(scope, &args, 0) {
                Some(name) => name,
                None => return,
            };

            let data = match crate::v8_helpers::uint8_array_bytes(scope, args.get(1)) {
                Ok(bytes) => bytes,
                Err(crate::v8_helpers::CopyRefusal::NotBytes(_)) => {
                    retval.set(v8::undefined(scope).into());
                    return;
                }
                Err(crate::v8_helpers::CopyRefusal::Threw) => return,
            };

            let algorithm = match algo.to_uppercase().as_str() {
                "SHA-1" => &digest::SHA1_FOR_LEGACY_USE_ONLY,
                "SHA-256" => &digest::SHA256,
                "SHA-384" => &digest::SHA384,
                "SHA-512" => &digest::SHA512,
                _ => {
                    retval.set(v8::undefined(scope).into());
                    return;
                }
            };

            let result = digest::digest(algorithm, &data);
            let result_bytes = result.as_ref();

            let Some(array_buffer) =
                crate::v8_helpers::array_buffer_or_range_error(scope, result_bytes.to_vec())
            else {
                return;
            };

            retval.set(array_buffer.into());
        },
    )
    .unwrap();

    let native_key = v8::String::new(scope, "__nativeDigest").unwrap();
    subtle_obj.set(scope, native_key.into(), digest_fn.into());

    // JS wrapper for digest that returns Promise
    let code = r#"
        // The helper, taken when this script loads (setup, before any
        // Application code): the code can replace the global, and the name it
        // reads must still be read without running a conversion of the code's
        // (vendor/VENDORED.md, patch 35).
        const __digestAlgoName = globalThis.__algorithmName;
        const __digestHashName = globalThis.__hashName;

        crypto.subtle.digest = function(algorithm, data) {
            return new Promise((resolve, reject) => {
                try {
                    let bytes;
                    if (data instanceof ArrayBuffer) {
                        bytes = new Uint8Array(data);
                    } else if (data instanceof Uint8Array) {
                        bytes = data;
                    } else {
                        reject(new Error('Data must be ArrayBuffer or Uint8Array'));
                        return;
                    }
                    const algoName = __digestAlgoName(algorithm);
                    const result = crypto.subtle.__nativeDigest(algoName, bytes);
                    if (result) {
                        resolve(result);
                    } else {
                        reject(new Error('Unsupported algorithm: ' + algoName));
                    }
                } catch (e) {
                    reject(e);
                }
            });
        };
    "#;

    let code_str = v8::String::new(scope, code).unwrap();
    let script = v8::Script::compile(scope, code_str, None).unwrap();
    script.run(scope).unwrap();
}
