// Copyright 2018-2025 the Deno authors. MIT license.

// TODO: maybe add a Payload type that holds scope & v8::Value
// so it can implement Deserialize by itself

// Classifies v8::Values into sub-types
#[derive(Debug)]
pub enum ValueType {
    Null,
    Bool,
    Number,
    BigInt,
    String,
    Array,
    ArrayBuffer,
    ArrayBufferView,
    Object,
}

impl ValueType {
    /// The kind of `v`, or `None` for a value a deserializer has no type for
    /// (a symbol, a private name). This used to panic: a call with a symbol
    /// ended the whole program (blackbox/CONTRACT.md, "Arguments").
    pub fn from_v8(v: v8::Local<v8::Value>) -> Option<ValueType> {
        if v.is_boolean() {
            Some(Self::Bool)
        } else if v.is_number() {
            Some(Self::Number)
        } else if v.is_string() {
            Some(Self::String)
        } else if v.is_array() {
            Some(Self::Array)
        } else if v.is_big_int() {
            Some(Self::BigInt)
        } else if v.is_array_buffer() {
            Some(Self::ArrayBuffer)
        } else if v.is_array_buffer_view() {
            Some(Self::ArrayBufferView)
        } else if v.is_object() {
            Some(Self::Object)
        } else if v.is_null_or_undefined() {
            Some(Self::Null)
        } else {
            None
        }
    }
}
