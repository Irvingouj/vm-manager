mod aes;
mod digest;
mod ecdsa;
mod hmac;
mod pbkdf2;
mod random;
mod rsa;

use crate::v8_helpers::throw_type_error;

/// Why a `Uint8Array` argument was not read: it is not one, or its bytes are
/// past the copy bound and the `RangeError` is thrown (the caller returns).
pub(super) enum Unreadable {
    NotAView(String),
    Threw,
}

/// Copies a Uint8Array argument out of the V8 heap, or names the argument
/// that is not one. A view past the request's buffer bound (a view on a
/// `WebAssembly.Memory` can be) is refused with a `RangeError` before a byte
/// is copied (blackbox/CONTRACT.md, "Bounds decided before the allocation",
/// "A native that copies what it is given").
pub(super) fn uint8_array_arg(
    scope: &mut v8::PinScope,
    op: &str,
    args: &v8::FunctionCallbackArguments,
    index: i32,
) -> Result<Vec<u8>, Unreadable> {
    match crate::v8_helpers::uint8_array_bytes(scope, args.get(index)) {
        Ok(bytes) => Ok(bytes),
        Err(crate::v8_helpers::CopyRefusal::NotBytes(_)) => Err(Unreadable::NotAView(format!(
            "{op}: argument {index} is not a Uint8Array"
        ))),
        Err(crate::v8_helpers::CopyRefusal::Threw) => Err(Unreadable::Threw),
    }
}

/// Setup crypto global object with getRandomValues and subtle
pub fn setup_crypto(scope: &mut v8::PinScope) {
    let context = scope.get_current_context();
    let global = context.global(scope);

    // Create crypto object and add it to global FIRST
    let crypto_obj = v8::Object::new(scope);
    let crypto_key = v8::String::new(scope, "crypto").unwrap();
    global.set(scope, crypto_key.into(), crypto_obj.into());

    // Create crypto.subtle object
    let subtle_obj = v8::Object::new(scope);
    let subtle_key = v8::String::new(scope, "subtle").unwrap();
    crypto_obj.set(scope, subtle_key.into(), subtle_obj.into());

    // Define the crypto classes (must be before importKey implementations)
    setup_crypto_classes(scope);

    // The copy an import takes of a key (bounded before it is made).
    setup_copy_bytes(scope, subtle_obj);

    // crypto.getRandomValues + crypto.randomUUID
    random::setup_get_random_values(scope, crypto_obj);
    random::setup_random_uuid(scope, crypto_obj);

    // crypto.subtle.digest
    digest::setup_digest(scope, subtle_obj);

    // crypto.subtle.sign/verify/importKey, chained: HMAC -> ECDSA -> RSA -> PBKDF2 -> AES
    hmac::setup_hmac(scope, subtle_obj);
    ecdsa::setup_ecdsa(scope, subtle_obj);
    rsa::setup_rsa(scope, subtle_obj);
    pbkdf2::setup_pbkdf2(scope, subtle_obj);
    aes::setup_aes(scope, subtle_obj);
}

/// Copies the bytes of a key (or any buffer source) into a buffer of the
/// host's own, bounded before a byte is copied: `importKey` takes a copy of the
/// key, as Web Crypto does, and a key past the request's buffer bound (a view
/// on a `WebAssembly.Memory` can be) is refused with a `RangeError`
/// (blackbox/CONTRACT.md, "Bounds decided before the allocation", "A native
/// that copies what it is given").
fn setup_copy_bytes(scope: &mut v8::PinScope, subtle_obj: v8::Local<v8::Object>) {
    let copy_fn = v8::Function::new(
        scope,
        |scope: &mut v8::PinScope,
         args: v8::FunctionCallbackArguments,
         mut retval: v8::ReturnValue| {
            // The copy becomes a buffer of the request's: its room is asked
            // for before the copy is made (vendor/VENDORED.md, patch 36).
            let buffer = match crate::v8_helpers::copy_into_array_buffer(scope, args.get(0)) {
                Ok(Some(buffer)) => buffer,
                Ok(None) => return,
                Err(crate::v8_helpers::CopyRefusal::NotBytes(_)) => {
                    return throw_type_error(scope, "a key is an ArrayBuffer or a view of one");
                }
                Err(crate::v8_helpers::CopyRefusal::Threw) => return,
            };

            retval.set(buffer.into());
        },
    )
    .unwrap();

    let key = v8::String::new(scope, "__nativeCopyBytes").unwrap();
    subtle_obj.set(scope, key.into(), copy_fn.into());
}

/// Define the globalThis crypto classes and a helper to create keys from importKey.
fn setup_crypto_classes(scope: &mut v8::PinScope) {
    let code = r#"
        globalThis.Crypto = class Crypto {
            constructor() {
                throw new TypeError('Illegal constructor');
            }
        };

        globalThis.SubtleCrypto = class SubtleCrypto {
            constructor() {
                throw new TypeError('Illegal constructor');
            }
        };

        // crypto and crypto.subtle are native plain objects, so instanceof only
        // answers once they carry the matching prototype.
        Object.setPrototypeOf(crypto, Crypto.prototype);
        Object.setPrototypeOf(crypto.subtle, SubtleCrypto.prototype);

        globalThis.CryptoKey = class CryptoKey {
            constructor(type, extractable, algorithm, usages, keyData) {
                this.type = type;
                this.extractable = extractable;
                this.algorithm = algorithm;
                this.usages = Object.freeze([...usages]);
                this.__keyData = keyData;
            }
        };

        // `String.prototype.valueOf` and `Function.prototype.call`, taken here
        // at setup, before any Application code: the code can replace either,
        // and a String object's own value must be read without running a
        // conversion of the code's (vendor/VENDORED.md, patch 35).
        const __stringValueOf = Function.prototype.call.bind(String.prototype.valueOf);
        const __stringValue = function(value) {
            try {
                return __stringValueOf(value);
            } catch (e) {
                return undefined;
            }
        };

        // The name of an AlgorithmIdentifier: a string, a dictionary's `name`
        // (a string, or a String object's own value), or a String object's own
        // value. Undefined for anything else, so a view where an algorithm
        // belongs is never turned into a string of its numbers. `name` is read
        // once, so a getter cannot answer differently to two reads.
        globalThis.__algorithmName = function(algorithm) {
            if (typeof algorithm === 'string') {
                return algorithm;
            }

            if (algorithm !== null && typeof algorithm === 'object') {
                const name = algorithm.name;

                if (typeof name === 'string') {
                    return name;
                }

                if (name !== null && typeof name === 'object') {
                    const member = __stringValue(name);

                    if (member !== undefined) {
                        return member;
                    }
                }

                return __stringValue(algorithm);
            }

            return undefined;
        };

        // The hash of an algorithm, the same way; `fallback` when it is not
        // given at all.
        globalThis.__hashName = function(hash, fallback) {
            if (hash === null || hash === undefined) {
                return fallback;
            }

            return globalThis.__algorithmName(hash);
        };

        // Helper used by all importKey implementations
        globalThis.__createCryptoKey = function(type, extractable, algorithm, usages, keyData) {
            return new CryptoKey(type, extractable, algorithm, usages, keyData);
        };
    "#;

    let code_str = v8::String::new(scope, code).unwrap();
    let script = v8::Script::compile(scope, code_str, None).unwrap();
    script.run(scope).unwrap();
}
