// Compression Streams, the `CompressionStream` and `DecompressionStream`
// interfaces.
// https://compression.spec.whatwg.org/
//
// The codec belongs to the host and carries state between chunks, so the id has
// to be released: on flush when the stream ends, on cancel when it does not.

(() => {
    'use strict';

    const FORMATS = ['deflate', 'deflate-raw', 'gzip'];

    // `String.prototype.valueOf` and `Function.prototype.call`, taken when the
    // surface loads, before any Application code: the code can replace either,
    // and a String object's own value must be read without running a conversion
    // of the code's (vendor/VENDORED.md, patch 35).
    const stringValueOf = Function.prototype.call.bind(String.prototype.valueOf);

    // The primitive of a String object; undefined for everything else.
    const formatOf = (value) => {
        if (typeof value === 'string') return value;

        if (value !== null && typeof value === 'object') {
            try {
                return stringValueOf(value);
            } catch (e) {
                return undefined;
            }
        }

        return undefined;
    };

    const transformFor = (format, decompress) => {
        // The format is a name: a string or a String object's own value, never
        // a view turned into a string of its numbers (vendor/VENDORED.md,
        // patch 35).
        const name = formatOf(format);

        if (name === undefined) {
            throw new TypeError("Unsupported compression format: the format is not a string");
        }

        if (!FORMATS.includes(name)) {
            throw new TypeError("Unsupported compression format: '" + name + "'");
        }

        let id = globalThis.__ow.compressionStart(name, decompress);

        return new globalThis.TransformStream({
            transform(chunk, controller) {
                let out;
                try {
                    out = globalThis.__ow.compressionPush(id, chunk);
                } catch (error) {
                    // A codec the host refuses (a bound of its, vendor/VENDORED.md
                    // patch 23) is gone: the stream fails, both sides, as the
                    // standard has a transform's failure do.
                    id = null;
                    throw error;
                }

                if (out.byteLength > 0) {
                    controller.enqueue(out);
                }
            },

            flush(controller) {
                let out;
                try {
                    out = globalThis.__ow.compressionFinish(id);
                } catch (error) {
                    id = null;
                    throw error;
                }
                id = null;

                if (out.byteLength > 0) {
                    controller.enqueue(out);
                }
            },

            cancel() {
                if (id !== null) {
                    globalThis.__ow.compressionDrop(id);
                    id = null;
                }
            },
        });
    };

    globalThis.CompressionStream = class CompressionStream {
        constructor(format) {
            const transform = transformFor(format, false);

            this.readable = transform.readable;
            this.writable = transform.writable;
        }
    };

    globalThis.DecompressionStream = class DecompressionStream {
        constructor(format) {
            const transform = transformFor(format, true);

            this.readable = transform.readable;
            this.writable = transform.writable;
        }
    };
})();
