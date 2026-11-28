use crate::v8_helpers::{throw_dom_exception, throw_type_error};
use ring::pbkdf2;
use std::num::NonZeroU32;
use v8;

use super::uint8_array_arg;

/// The most bits one derivation may answer, and the most work it may take:
/// `iterations` times the hash blocks derived (blackbox/CONTRACT.md, "Bounds
/// decided before the allocation"). The bits are a multiple of 8; the work of
/// a derivation of 4,096 bits of SHA-256 (16 blocks) is at most 125,000
/// iterations.
const MAX_LENGTH_BITS: f64 = 4096.0;
const MAX_WORK: u64 = 2_000_000;

/// Why an argument stops a derivation: a bound of this ticket (an
/// `OperationError`, as Web Crypto refuses a derivation) or an argument that is
/// not what the op takes (a `TypeError`).
enum Refusal {
    Operation(String),
    Argument(String),
    /// The copy bound refused an argument and the `RangeError` is thrown.
    Threw,
}

impl From<String> for Refusal {
    fn from(message: String) -> Self {
        Self::Argument(message)
    }
}

impl From<super::Unreadable> for Refusal {
    fn from(why: super::Unreadable) -> Self {
        match why {
            super::Unreadable::NotAView(message) => Refusal::Argument(message),
            super::Unreadable::Threw => Refusal::Threw,
        }
    }
}

struct Derivation {
    algorithm: pbkdf2::Algorithm,
    password: Vec<u8>,
    salt: Vec<u8>,
    iterations: NonZeroU32,
    length_bytes: usize,
}

/// The derivation `(hash, password, salt, iterations, lengthBits)` asks for,
/// or the argument that stops it. Every bound is decided here, before the
/// output is allocated or any work is done.
fn derivation(
    scope: &mut v8::PinScope,
    args: &v8::FunctionCallbackArguments,
) -> Result<Derivation, Refusal> {
    // A name: a string of at most 1 KiB, and a view here is refused.
    let Some(hash) = crate::v8_helpers::name_arg(scope, args, 0) else {
        // The TypeError is thrown; none is thrown over it.
        return Err(Refusal::Threw);
    };
    let (algorithm, hash_bytes) = match hash.to_uppercase().as_str() {
        "SHA-1" => (pbkdf2::PBKDF2_HMAC_SHA1, 20),
        "SHA-256" => (pbkdf2::PBKDF2_HMAC_SHA256, 32),
        "SHA-384" => (pbkdf2::PBKDF2_HMAC_SHA384, 48),
        "SHA-512" => (pbkdf2::PBKDF2_HMAC_SHA512, 64),
        _ => return Err(Refusal::Argument(format!("PBKDF2: unknown hash \"{hash}\""))),
    };

    let password = uint8_array_arg(scope, "PBKDF2", args, 1)?;
    let salt = uint8_array_arg(scope, "PBKDF2", args, 2)?;

    let iterations_value = args.get(3);
    if !iterations_value.is_number() {
        return Err(Refusal::Argument(
            "PBKDF2: the iteration count is not a number".into(),
        ));
    }
    // A number was checked, so this cannot throw.
    let iterations_value = iterations_value.number_value(scope).unwrap_or(f64::NAN);
    if !iterations_value.is_finite() || iterations_value < 1.0 {
        return Err(Refusal::Argument(
            "PBKDF2: the iteration count must be at least 1".into(),
        ));
    }
    let iterations_u64 = iterations_value as u64;
    let Some(iterations) = NonZeroU32::new(iterations_u64.min(u64::from(u32::MAX)) as u32) else {
        return Err(Refusal::Argument(
            "PBKDF2: the iteration count must be at least 1".into(),
        ));
    };

    let length_value = args.get(4);
    if !length_value.is_number() {
        return Err(Refusal::Argument("PBKDF2: the length is not a number".into()));
    }
    let length_value = length_value.number_value(scope).unwrap_or(f64::NAN);
    // The standard's length is a multiple of 8, and this ticket's bound is
    // 4,096 bits: past either, nothing is allocated (a NaN or a negative
    // length is here too).
    if !length_value.is_finite()
        || length_value < 0.0
        || length_value > MAX_LENGTH_BITS
        || length_value.fract() != 0.0
        || (length_value as u64) % 8 != 0
    {
        return Err(Refusal::Operation(format!(
            "PBKDF2: the length is at most {MAX_LENGTH_BITS} bits and a multiple of 8; this one is {length_value}"
        )));
    }
    let length_bytes = (length_value as u64 / 8) as usize;

    // The work is bounded before the derivation starts: an iteration count a
    // turn cannot be interrupted in the middle of.
    let blocks = (length_bytes as u64).div_ceil(hash_bytes);
    if iterations_u64.saturating_mul(blocks) > MAX_WORK {
        return Err(Refusal::Operation(format!(
            "PBKDF2: iterations times the hash blocks derived is at most {MAX_WORK}; {} x {blocks} is past it",
            iterations_u64
        )));
    }

    Ok(Derivation {
        algorithm,
        password,
        salt,
        iterations,
        length_bytes,
    })
}

pub(super) fn setup_pbkdf2(scope: &mut v8::PinScope, subtle_obj: v8::Local<v8::Object>) {
    // Native PBKDF2: __nativePbkdf2DeriveBits(hashAlgo, password, salt, iterations, lengthBits) -> ArrayBuffer
    let derive_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut retval: v8::ReturnValue| {
            let derivation = match derivation(scope, &args) {
                Ok(derivation) => derivation,
                Err(Refusal::Operation(message)) => {
                    return throw_dom_exception(scope, "OperationError", &message);
                }
                Err(Refusal::Argument(message)) => return throw_type_error(scope, &message),
                Err(Refusal::Threw) => return,
            };

            // At most 512 bytes: the bound above is decided before this line.
            let mut out = vec![0u8; derivation.length_bytes];
            pbkdf2::derive(
                derivation.algorithm,
                derivation.iterations,
                &derivation.salt,
                &derivation.password,
                &mut out,
            );

            let Some(buffer) = crate::v8_helpers::array_buffer_or_range_error(scope, out) else {
                return;
            };

            retval.set(buffer.into());
        },
    )
    .unwrap();

    let derive_key = v8::String::new(scope, "__nativePbkdf2DeriveBits").unwrap();
    subtle_obj.set(scope, derive_key.into(), derive_fn.into());

    // JS wrappers: extend importKey for PBKDF2 and add deriveBits
    let code = r#"
        // The helper, taken when this script loads (setup, before any
        // Application code): the code can replace the global, and the name it
        // reads must still be read without running a conversion of the code's
        // (vendor/VENDORED.md, patch 35).
        const __pbkdf2AlgoName = globalThis.__algorithmName;
        const __pbkdf2HashName = globalThis.__hashName;

        const __rsaImportKey = crypto.subtle.importKey;

        crypto.subtle.importKey = function(format, keyData, algorithm, extractable, keyUsages) {
            return new Promise((resolve, reject) => {
                try {
                    // The algorithm's name is a name (vendor/VENDORED.md,
                    // patch 35).
                    const algoName = __pbkdf2AlgoName(algorithm);
                    if (typeof algoName !== 'string') {
                        reject(new TypeError('importKey: the algorithm is not a name'));
                        return;
                    }

                    if (algoName === 'PBKDF2') {
                        if (format !== 'raw') {
                            reject(new Error('Only "raw" format is supported for PBKDF2'));
                            return;
                        }

                        let keyBytes;
                        if (keyData instanceof ArrayBuffer || ArrayBuffer.isView(keyData)) {
                            // Web Crypto takes a copy of the key; the copy is
                            // bounded (vendor/VENDORED.md, patch 25).
                            keyBytes = new Uint8Array(crypto.subtle.__nativeCopyBytes(keyData));
                        } else if (typeof keyData === 'string') {
                            keyBytes = new TextEncoder().encode(keyData);
                        } else {
                            reject(new Error('Key data must be ArrayBuffer, Uint8Array, or string'));
                            return;
                        }

                        resolve(__createCryptoKey(
                            'secret', extractable,
                            { name: 'PBKDF2' },
                            keyUsages, keyBytes
                        ));
                    } else {
                        __rsaImportKey.call(crypto.subtle, format, keyData, algorithm, extractable, keyUsages)
                            .then(resolve)
                            .catch(reject);
                    }
                } catch (e) {
                    reject(e);
                }
            });
        };

        crypto.subtle.deriveBits = function(algorithm, baseKey, length) {
            return new Promise((resolve, reject) => {
                try {
                    const algoName = __pbkdf2AlgoName(algorithm);

                    if (algoName !== 'PBKDF2') {
                        reject(new Error('Only PBKDF2 algorithm is supported for deriveBits'));
                        return;
                    }

                    if (!baseKey.__keyData || baseKey.algorithm.name !== 'PBKDF2') {
                        reject(new Error('Invalid key for PBKDF2'));
                        return;
                    }

                    let salt;
                    if (algorithm.salt instanceof ArrayBuffer) {
                        salt = new Uint8Array(algorithm.salt);
                    } else if (algorithm.salt instanceof Uint8Array) {
                        salt = algorithm.salt;
                    } else {
                        reject(new Error('Salt must be ArrayBuffer or Uint8Array'));
                        return;
                    }

                    const iterations = algorithm.iterations;
                    if (!iterations || iterations < 1) {
                        reject(new Error('Iterations must be a positive number'));
                        return;
                    }

                    const hashName = __pbkdf2HashName(algorithm.hash, undefined);

                    resolve(crypto.subtle.__nativePbkdf2DeriveBits(
                        hashName, baseKey.__keyData, salt, iterations, length
                    ));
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
